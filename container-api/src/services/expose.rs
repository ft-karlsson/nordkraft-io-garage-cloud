// src/services/expose.rs
//
// Public TCP ports ("expose"): the rules, not the plumbing.
//
// An exposure makes one port of one container reachable from the internet for
// anything that is not HTTP(S). The platform is private by default, so this
// module is deliberately strict about HOW a port gets opened:
//
//   - a source allowlist is required; "any source" is a separate flag
//   - allowlist entries are normalised and must be public addresses
//   - well-known unauthenticated services need an explicit confirmation
//   - every exposure has a name derived from its row id (`nk_exp_<id>`), so
//     the edge objects can be found and removed without stored ids
//
// The edge itself (pfSense + HAProxy today) is behind `PublicPortBackend` in
// expose_backend.rs. Design: Project doc claude/public-ports-design.md.

use std::net::{Ipv4Addr, Ipv6Addr};

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use tracing::{info, warn};

use crate::services::expose_backend::{ExposureSpec, PublicPortBackend};
use crate::services::pfsense_client::PfSenseClientTrait;
use crate::storage::{self, ExposureDb};

/// Most allowlist entries one exposure may carry.
pub const MAX_ALLOW_ENTRIES: usize = 32;

// ============= CONFIG =============

/// Settings resolved once at startup (main.rs) and managed by Rocket.
#[derive(Clone, Debug)]
pub struct ExposeConfig {
    /// false = the API answers "not enabled" (no edge to program).
    pub enabled: bool,
    /// true = the backend only records what it would do (dev mode).
    pub simulated: bool,
    /// Public name of port-mode exposures, and the parent of SNI names:
    /// `tcp.<base domain>`.
    pub domain: String,
    /// The platform's base domain (custom hostnames may not live under it).
    pub base_domain: String,
    /// The public IPv4 address the edge listens on.
    pub public_ip: String,
    /// The one shared port all SNI-mode exposures use.
    pub sni_port: u16,
    /// Inclusive range port-mode exposures are taken from.
    pub port_min: i32,
    pub port_max: i32,
    /// May tenants open a port to every source address (`--public`)?
    pub allow_public: bool,
    /// Used when the plan row has no limit (should not happen after the
    /// migration; kept so a missing column never means "unlimited").
    pub default_max_per_user: i64,
    /// Seconds between reconciler passes.
    pub reconcile_interval_seconds: u64,
    /// Seconds between full "do the edge objects still exist" checks.
    pub verify_interval_seconds: u64,
}

impl ExposeConfig {
    pub fn from_env(dev_mode: bool) -> Self {
        let env_or = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
        let num = |k: &str, d: i64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(d)
        };
        let flag = |k: &str, d: bool| std::env::var(k).map(|v| v == "true").unwrap_or(d);

        let base_domain = env_or("INGRESS_BASE_DOMAIN", "example.dk");
        let ingress_enabled = flag("INGRESS_ENABLED", false);
        let pfsense_configured = std::env::var("PFSENSE_API_URL").is_ok_and(|v| !v.is_empty())
            && std::env::var("PFSENSE_API_KEY").is_ok_and(|v| !v.is_empty());
        let real_edge = ingress_enabled && pfsense_configured;

        let port_min = num("EXPOSE_PORT_MIN", 10000).clamp(1024, 65535) as i32;
        let port_max = (num("EXPOSE_PORT_MAX", 10999).clamp(1024, 65535) as i32).max(port_min);

        Self {
            enabled: flag("EXPOSE_ENABLED", true) && (real_edge || dev_mode),
            simulated: !real_edge,
            domain: env_or("EXPOSE_DOMAIN", &format!("tcp.{}", base_domain)),
            base_domain,
            public_ip: env_or("INGRESS_PUBLIC_IP", "203.0.113.1"),
            sni_port: num("EXPOSE_SNI_PORT", 8443).clamp(1, 65535) as u16,
            port_min,
            port_max,
            allow_public: flag("EXPOSE_ALLOW_PUBLIC", true),
            default_max_per_user: num("EXPOSE_MAX_PER_USER", 5),
            reconcile_interval_seconds: num("EXPOSE_RECONCILE_INTERVAL", 60).max(10) as u64,
            verify_interval_seconds: num("EXPOSE_VERIFY_INTERVAL", 600).max(60) as u64,
        }
    }
}

// ============= NAMES =============

/// The one name every edge object of an exposure carries.
pub fn object_name(id: i64) -> String {
    format!("nk_exp_{}", id)
}

/// Parse `nk_exp_<id>` (exactly; `nk_exp_12x` and `xnk_exp_12` are not ours).
/// Token-exact on purpose: substring matching is the recurring bug here.
pub fn parse_object_name(name: &str) -> Option<i64> {
    let digits = name.strip_prefix("nk_exp_")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Public address a client connects to.
pub fn public_address(cfg: &ExposeConfig, e: &ExposureDb) -> (String, u16) {
    match (e.mode.as_str(), e.public_port, e.hostname.as_deref()) {
        ("sni", _, Some(host)) => (host.to_string(), cfg.sni_port),
        (_, Some(port), _) => (cfg.domain.clone(), port as u16),
        _ => (cfg.domain.clone(), 0),
    }
}

// ============= ALLOWLIST =============

#[derive(Debug, PartialEq, Eq)]
pub enum AllowError {
    Empty,
    TooMany(usize),
    Invalid(String),
    WrongFamily(String, &'static str),
    NotPublic(String),
    TooWide(String),
}

impl std::fmt::Display for AllowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AllowError::Empty => write!(
                f,
                "An allowlist is required: --allow <address or CIDR>[,…]. \
                 To open the port to every address, say so with --public."
            ),
            AllowError::TooMany(n) => write!(
                f,
                "{} allowlist entries; at most {} are allowed",
                n, MAX_ALLOW_ENTRIES
            ),
            AllowError::Invalid(s) => write!(
                f,
                "'{}' is not an address or CIDR (examples: 203.0.113.7, 198.51.100.0/24)",
                s
            ),
            AllowError::WrongFamily(s, want) => {
                write!(f, "'{}' is the wrong address family; this needs {}", s, want)
            }
            AllowError::NotPublic(s) => write!(
                f,
                "'{}' is a private or reserved address and can never arrive from the internet. \
                 Use the public address the client connects from.",
                s
            ),
            AllowError::TooWide(s) => write!(
                f,
                "'{}' is too wide for an allowlist. To open the port to every address, use --public.",
                s
            ),
        }
    }
}

fn v4_is_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 CGNAT
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || o[0] >= 240)
}

fn v6_is_public(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // fc00::/7 unique local
        || (s[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || ip.to_ipv4_mapped().is_some())
}

/// One IPv4 entry → canonical `a.b.c.d/len` with host bits cleared.
fn normalize_v4(entry: &str) -> Result<String, AllowError> {
    let (addr, len) = match entry.split_once('/') {
        Some((a, l)) => (
            a,
            l.parse::<u8>()
                .map_err(|_| AllowError::Invalid(entry.to_string()))?,
        ),
        None => (entry, 32),
    };
    let ip: Ipv4Addr = addr
        .parse()
        .map_err(|_| AllowError::Invalid(entry.to_string()))?;
    if len > 32 {
        return Err(AllowError::Invalid(entry.to_string()));
    }
    if len < 8 {
        return Err(AllowError::TooWide(entry.to_string()));
    }
    let mask = u32::MAX << (32 - len as u32);
    let net = Ipv4Addr::from(u32::from(ip) & mask);
    if !v4_is_public(net) {
        return Err(AllowError::NotPublic(entry.to_string()));
    }
    Ok(format!("{}/{}", net, len))
}

/// One IPv6 entry → canonical `addr/len` with host bits cleared.
fn normalize_v6(entry: &str) -> Result<String, AllowError> {
    let (addr, len) = match entry.split_once('/') {
        Some((a, l)) => (
            a,
            l.parse::<u8>()
                .map_err(|_| AllowError::Invalid(entry.to_string()))?,
        ),
        None => (entry, 128),
    };
    let ip: Ipv6Addr = addr
        .parse()
        .map_err(|_| AllowError::Invalid(entry.to_string()))?;
    if len > 128 {
        return Err(AllowError::Invalid(entry.to_string()));
    }
    if len < 16 {
        return Err(AllowError::TooWide(entry.to_string()));
    }
    let bits = u128::from(ip);
    let mask = u128::MAX << (128 - len as u32);
    let net = Ipv6Addr::from(bits & mask);
    if !v6_is_public(net) {
        return Err(AllowError::NotPublic(entry.to_string()));
    }
    Ok(format!("{}/{}", net, len))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

/// Normalise a tenant-supplied allowlist: trims, splits on commas, clears
/// host bits, de-duplicates, sorts. Refuses private/reserved ranges, the
/// wrong family, anything wider than a /8 (v4) or /16 (v6), and "any".
/// An empty result is an error: no allowlist never means "everyone".
pub fn normalize_allowlist(raw: &[String], family: Family) -> Result<Vec<String>, AllowError> {
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        for entry in item.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            if entry.eq_ignore_ascii_case("any") || entry == "0.0.0.0/0" || entry == "::/0" {
                return Err(AllowError::TooWide(entry.to_string()));
            }
            let is_v6 = entry.contains(':');
            let cidr = match (family, is_v6) {
                (Family::V4, false) => normalize_v4(entry)?,
                (Family::V6, true) => normalize_v6(entry)?,
                (Family::V4, true) => {
                    return Err(AllowError::WrongFamily(
                        entry.to_string(),
                        "IPv4 (the public port listens on IPv4; for IPv6 use `nordkraft ipv6 open --allow`)",
                    ))
                }
                (Family::V6, false) => {
                    return Err(AllowError::WrongFamily(entry.to_string(), "IPv6"))
                }
            };
            if !out.contains(&cidr) {
                out.push(cidr);
            }
        }
    }
    if out.is_empty() {
        return Err(AllowError::Empty);
    }
    if out.len() > MAX_ALLOW_ENTRIES {
        return Err(AllowError::TooMany(out.len()));
    }
    out.sort();
    Ok(out)
}

// ============= GUARD RAILS =============

/// Services that ship without authentication by default. The port number
/// proves nothing either way, so this only ever produces a warning that has
/// to be confirmed — never a refusal.
pub fn risky_port_warning(target_port: u16) -> Option<&'static str> {
    match target_port {
        6379 => Some("Redis has no authentication by default. Set `requirepass` (or ACLs) before exposing it."),
        27017 => Some("MongoDB has no authentication by default. Enable access control before exposing it."),
        9200 | 9300 => Some("Elasticsearch/OpenSearch may run without security enabled. Check that authentication is on before exposing it."),
        11211 => Some("memcached has no authentication. It should not be exposed at all."),
        2375 => Some("Port 2375 is the unauthenticated Docker API: whoever reaches it controls the host."),
        2379 | 2380 => Some("etcd has no authentication by default. Enable client certificate auth before exposing it."),
        9092 => Some("9092 is Kafka's conventional PLAINTEXT listener: no encryption, no authentication. Expose a SASL_SSL or mTLS listener instead."),
        5984 => Some("CouchDB may run in admin-party mode (no authentication). Check before exposing it."),
        _ => None,
    }
}

/// Everything the tenant has to say yes to before this exposure is created.
pub fn confirmation_warnings(target_port: u16, is_public: bool, mode: &str) -> Vec<String> {
    let mut w = Vec::new();
    if is_public {
        w.push(
            "--public opens this port to EVERY address on the internet. Scanners find new ports \
             within hours and will try default and weak passwords. The platform cannot check that \
             your service authenticates its clients."
                .to_string(),
        );
    }
    if let Some(msg) = risky_port_warning(target_port) {
        w.push(msg.to_string());
    }
    if mode == "port" && matches!(target_port, 5432 | 3306 | 1433) && is_public {
        w.push(
            "Database protocols start in clear text unless the server enforces TLS. Require TLS \
             and strong passwords (Postgres: `hostssl … scram-sha-256`)."
                .to_string(),
        );
    }
    w
}

// ============= SNI HOSTNAMES =============

/// A DNS label from free text: lowercase, [a-z0-9-], no leading/trailing or
/// doubled hyphen, at most `max` characters. Empty input yields "x".
pub fn sanitize_label(raw: &str, max: usize) -> String {
    let mut out = String::new();
    for c in raw.to_ascii_lowercase().chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '-'
        };
        if c == '-' && (out.is_empty() || out.ends_with('-')) {
            continue;
        }
        out.push(c);
        if out.len() >= max {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "x".to_string()
    } else {
        out
    }
}

/// Validate a tenant-chosen label for `<label>.<expose domain>`.
pub fn validate_label(label: &str) -> Result<String, String> {
    let l = label.trim().to_ascii_lowercase();
    if l.len() < 3 || l.len() > 50 {
        return Err("A name must be 3-50 characters".to_string());
    }
    if !l
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || l.starts_with('-')
        || l.ends_with('-')
        || l.contains("--")
    {
        return Err(
            "A name may contain lowercase letters, digits and single hyphens, and must start \
             and end with a letter or digit"
                .to_string(),
        );
    }
    Ok(l)
}

/// The TXT token that proves a tenant controls a hostname of their own.
/// Deterministic on purpose: nothing has to be stored before the tenant has
/// added the record, and the value binds the hostname to THIS account — a
/// record someone else publishes for their own account is a different value.
pub fn hostname_token(user_id: &str, hostname: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"nordkraft-expose:");
    h.update(user_id.as_bytes());
    h.update(b":");
    h.update(hostname.as_bytes());
    hex::encode(h.finalize())[..32].to_string()
}

// ============= SPEC + TEARDOWN =============

/// Short, plain text for descriptions on the firewall: who and what. Kept
/// under 40 characters so `nk_exp_<id> <label>` fits pfSense's 52-character
/// rule description, and limited to characters that are safe there.
pub fn edge_label(user_id: &str, container_name: &str, target_port: i32) -> String {
    let clean = |s: &str, max: usize| -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(max)
            .collect()
    };
    format!(
        "{} {}:{}",
        clean(user_id, 8),
        clean(container_name, 22),
        target_port
    )
}

/// Turn a row into what the edge has to look like. `node_lan_ip` is the LAN
/// address of the node the container runs on (needed for the /32 route).
pub fn spec_for(e: &ExposureDb, target_ip: &str, node_lan_ip: Option<String>) -> ExposureSpec {
    ExposureSpec {
        id: e.id,
        sni_hostname: if e.mode == "sni" {
            e.hostname.clone()
        } else {
            None
        },
        public_port: e.public_port.map(|p| p as u16),
        target_ip: target_ip.to_string(),
        target_port: e.target_port as u16,
        node_lan_ip,
        allow: if e.is_public {
            Vec::new()
        } else {
            e.allow_cidrs.clone()
        },
        label: edge_label(&e.user_id, &e.container_name, e.target_port),
    }
}

/// Remove the edge objects of one exposure, and the shared /32 route when
/// nothing else uses the container address any more. Tolerant of missing
/// pieces. Returns what could not be removed; the caller decides about the row.
pub async fn teardown_edge(
    pool: &PgPool,
    backend: &Arc<dyn PublicPortBackend>,
    pfsense: &Arc<dyn PfSenseClientTrait>,
    e: &ExposureDb,
) -> Vec<String> {
    let mut warnings = match backend.remove(e.id).await {
        Ok(w) => w,
        Err(err) => vec![format!("edge cleanup: {}", err)],
    };

    if let Some(ip) = e.target_ip.as_deref().filter(|ip| !ip.contains(':')) {
        match storage::ip_still_routed_excluding_exposure(pool, ip, e.id).await {
            Ok(true) => {}
            Ok(false) => {
                if let Err(err) = pfsense
                    .remove_static_route_by_destination(&format!("{}/32", ip))
                    .await
                {
                    warnings.push(format!("static route cleanup: {}", err));
                }
            }
            // Fail safe: an orphaned /32 route is harmless, a missing one
            // breaks a sibling.
            Err(err) => warnings.push(format!(
                "could not check static-route sharing ({}); route kept",
                err
            )),
        }
    }

    for w in &warnings {
        warn!("Teardown {}: {}", object_name(e.id), w);
    }
    warnings
}

/// Close the port of every exposure of one container, keeping the rows.
/// Called BEFORE a container is removed, so a port never outlives what it
/// points at. A row whose edge is closed becomes 'disabled'; one that could
/// not be closed becomes 'removing' and the reconciler finishes it, because
/// an open port with no row would be invisible.
pub async fn close_for_container(
    pool: &PgPool,
    backend: &Arc<dyn PublicPortBackend>,
    user_id: &str,
    container: &str,
) -> Vec<String> {
    let rows = match storage::list_exposures_for_container(pool, user_id, container).await {
        Ok(r) => r,
        Err(e) => return vec![format!("could not list public ports: {}", e)],
    };
    let mut all = Vec::new();
    for e in rows {
        let warnings = match backend.remove(e.id).await {
            Ok(w) => w,
            Err(err) => vec![format!("edge cleanup: {}", err)],
        };
        if warnings.is_empty() {
            let _ = storage::set_exposure_status(pool, e.id, "disabled", None).await;
        } else {
            let _ =
                storage::set_exposure_status(pool, e.id, "removing", Some(&warnings.join("; ")))
                    .await;
            all.push(format!(
                "public port for {}:{} not fully closed yet ({}); it is retried automatically",
                e.container_name,
                e.target_port,
                warnings.join("; ")
            ));
        }
    }
    all
}

/// The container is gone: delete the rows whose port `close_for_container`
/// closed, and the /32 route when nothing else uses the address.
pub async fn forget_closed_for_container(
    pool: &PgPool,
    pfsense: &Arc<dyn PfSenseClientTrait>,
    user_id: &str,
    container: &str,
) -> Vec<String> {
    let rows = match storage::list_exposures_for_container(pool, user_id, container).await {
        Ok(r) => r,
        Err(e) => return vec![format!("could not list public ports: {}", e)],
    };
    let mut all = Vec::new();
    for e in rows.iter().filter(|e| e.status == "disabled") {
        if let Some(ip) = e.target_ip.as_deref().filter(|ip| !ip.contains(':')) {
            if let Ok(false) = storage::ip_still_routed_excluding_exposure(pool, ip, e.id).await {
                if let Err(err) = pfsense
                    .remove_static_route_by_destination(&format!("{}/32", ip))
                    .await
                {
                    warn!("{}: static route not removed: {}", object_name(e.id), err);
                }
            }
        }
        match storage::delete_exposure(pool, e.id).await {
            Ok(_) => {
                info!(
                    "🔒 Exposure {} closed with its container {}",
                    object_name(e.id),
                    container
                );
                storage::record_expose_event(
                    pool,
                    user_id,
                    container,
                    &format!(
                        "Public port for {}:{} closed: container removed",
                        e.container_name, e.target_port
                    ),
                    true,
                )
                .await;
            }
            Err(err) => all.push(format!("public port row {}: {}", e.id, err)),
        }
    }
    all
}

/// Bounds for `--ttl` (the CLI turns 30m / 24h / 7d into seconds).
pub fn ttl_bounds_ok(seconds: i64) -> Result<(), String> {
    const MIN: i64 = 300;
    const MAX: i64 = 365 * 24 * 3600;
    if seconds < MIN {
        return Err("ttl must be at least 5 minutes".to_string());
    }
    if seconds > MAX {
        return Err("ttl must be at most 365 days (omit it for no expiry)".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(list: &[&str]) -> Result<Vec<String>, AllowError> {
        normalize_allowlist(
            &list.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            Family::V4,
        )
    }

    #[test]
    fn allowlist_normalises_and_sorts() {
        assert_eq!(
            v4(&["8.8.8.8", " 1.2.3.77/24 ,8.8.8.8/32"]).unwrap(),
            vec!["1.2.3.0/24".to_string(), "8.8.8.8/32".to_string()]
        );
    }

    #[test]
    fn allowlist_is_never_empty_and_never_any() {
        assert_eq!(v4(&[]), Err(AllowError::Empty));
        assert_eq!(v4(&[" , "]), Err(AllowError::Empty));
        assert!(matches!(v4(&["0.0.0.0/0"]), Err(AllowError::TooWide(_))));
        assert!(matches!(v4(&["any"]), Err(AllowError::TooWide(_))));
        assert!(matches!(v4(&["8.0.0.0/7"]), Err(AllowError::TooWide(_))));
        assert!(v4(&["8.0.0.0/8"]).is_ok());
    }

    #[test]
    fn allowlist_refuses_private_and_reserved() {
        for bad in [
            "10.0.0.5",
            "192.168.1.0/24",
            "172.16.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "224.0.0.1",
            "240.0.0.1",
            "0.1.2.3",
        ] {
            assert!(
                matches!(v4(&[bad]), Err(AllowError::NotPublic(_))),
                "{bad} should be refused"
            );
        }
    }

    #[test]
    fn allowlist_refuses_garbage_and_wrong_family() {
        assert!(matches!(v4(&["1.2.3"]), Err(AllowError::Invalid(_))));
        assert!(matches!(v4(&["1.2.3.4/33"]), Err(AllowError::Invalid(_))));
        assert!(matches!(v4(&["example.com"]), Err(AllowError::Invalid(_))));
        assert!(matches!(
            v4(&["2a05:f6c3::1"]),
            Err(AllowError::WrongFamily(..))
        ));
        let v6 = normalize_allowlist(&["2a05:f6c3:444e::17/48".to_string()], Family::V6).unwrap();
        assert_eq!(v6, vec!["2a05:f6c3:444e::/48".to_string()]);
        assert!(matches!(
            normalize_allowlist(&["8.8.8.8".to_string()], Family::V6),
            Err(AllowError::WrongFamily(..))
        ));
        assert!(matches!(
            normalize_allowlist(&["fd00::1".to_string()], Family::V6),
            Err(AllowError::NotPublic(_))
        ));
        assert!(matches!(
            normalize_allowlist(&["::/0".to_string()], Family::V6),
            Err(AllowError::TooWide(_))
        ));
    }

    #[test]
    fn allowlist_caps_entries() {
        let many: Vec<String> = (0..40).map(|i| format!("8.8.{}.0/24", i)).collect();
        assert_eq!(
            normalize_allowlist(&many, Family::V4),
            Err(AllowError::TooMany(40))
        );
    }

    #[test]
    fn object_names_are_token_exact() {
        assert_eq!(object_name(12), "nk_exp_12");
        assert_eq!(parse_object_name("nk_exp_12"), Some(12));
        assert_eq!(parse_object_name("nk_exp_1"), Some(1));
        assert_eq!(parse_object_name("nk_exp_12x"), None);
        assert_eq!(parse_object_name("xnk_exp_12"), None);
        assert_eq!(parse_object_name("nk_exp_"), None);
        assert_eq!(parse_object_name("nk_exp_12_src"), None);
        assert_eq!(parse_object_name("nk_sni"), None);
    }

    #[test]
    fn labels() {
        assert_eq!(sanitize_label("My_App--01", 40), "my-app-01");
        assert_eq!(sanitize_label("---", 40), "x");
        assert_eq!(sanitize_label("abcdef", 3), "abc");
        assert!(validate_label("kafka-0").is_ok());
        assert!(validate_label("ab").is_err());
        assert!(validate_label("-abc").is_err());
        assert!(validate_label("a--b").is_err());
        assert!(validate_label("a.b").is_err());
    }

    #[test]
    fn warnings_need_a_reason() {
        assert!(confirmation_warnings(5432, false, "port").is_empty());
        assert_eq!(confirmation_warnings(6379, false, "port").len(), 1);
        assert_eq!(confirmation_warnings(8443, true, "sni").len(), 1);
        assert_eq!(confirmation_warnings(5432, true, "port").len(), 2);
    }

    #[test]
    fn hostname_token_binds_account_and_name() {
        let a = hostname_token("user-a", "db.example.com");
        assert_eq!(a.len(), 32);
        assert_eq!(a, hostname_token("user-a", "db.example.com"));
        assert_ne!(a, hostname_token("user-b", "db.example.com"));
        assert_ne!(a, hostname_token("user-a", "db2.example.com"));
    }

    #[test]
    fn edge_labels_fit_a_rule_description() {
        let l = edge_label(
            "0123456789abcdef",
            "a-very-long-container-name-that-goes-on-and-on",
            65535,
        );
        assert_eq!(l, "01234567 a-very-long-container-:65535");
        assert!(format!("nk_exp_999999 {}", l).len() <= 52);
        assert_eq!(edge_label("u", "we\"ird name<>", 80), "u weirdname:80");
    }

    #[test]
    fn ttl_bounds() {
        assert!(ttl_bounds_ok(299).is_err());
        assert!(ttl_bounds_ok(300).is_ok());
        assert!(ttl_bounds_ok(366 * 24 * 3600).is_err());
    }
}
