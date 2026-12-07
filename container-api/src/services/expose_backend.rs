// src/services/expose_backend.rs
//
// The edge behind `nordkraft expose`: what actually opens a port.
//
// `PublicPortBackend` is the seam. Today there is one real implementation —
// pfSense + the HAProxy package through the pfSense REST API v2 — and a
// recording one for dev mode. A DNAT or nftables backend goes behind the same
// trait later without touching routes or the reconciler.
//
// HOW THE PFSENSE BACKEND IS BUILT
// ================================
// Port mode, per exposure `nk_exp_<id>`:
//   alias     nk_exp_<id>   (network)  the allowlist; absent when public
//   backend   nk_exp_<id>              one server: the container
//   frontend  nk_exp_<id>   type tcp   listens on <wan>:<public port>
//   WAN rule  descr "nk_exp_<id> …"    pass tcp from alias (or any) to that port
//
//   The allowlist lives in pf: a packet from anyone else never reaches
//   HAProxy, and changing the list rewrites the alias only — no HAProxy
//   reload, no dropped connections.
//
// SNI mode, one shared frontend `nk_sni` (type https = TCP mode with
// ClientHello inspection) on one port, open in pf. Per exposure:
//   backend   nk_exp_<id>
//   ACL       nk_exp_<id>_sni   ssl_sni_matches <hostname>
//   ACL       nk_exp_<id>_src   source_ip <cidr> <cidr> …   (absent when public)
//   action    use_backend nk_exp_<id> if nk_exp_<id>_sni nk_exp_<id>_src
//
//   No default backend: a connection whose SNI or source matches nothing is
//   closed.
//
// RULES THIS FILE FOLLOWS
// - Objects are found by NAME, never by a stored id. pfSense ids are array
//   indexes: they shift on every delete and on restore. Lists are re-read
//   before every delete.
// - Every operation is idempotent: `ensure` creates what is missing and
//   patches what differs; `remove` tolerates anything already gone.
// - Writes are serialised (one mutex). The pfSense config is one XML file.
// - Field names match the REST API models (HAProxyFrontend, HAProxyBackend,
//   FirewallAlias, FirewallRule). The request shapes are pinned by tests.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::services::expose::{object_name, parse_object_name};
use crate::services::pfsense_client::PfSenseClientTrait;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Name of the one frontend all SNI-mode exposures share.
pub const SNI_FRONTEND: &str = "nk_sni";

// ============= TYPES =============

/// What the edge has to look like for one exposure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExposureSpec {
    pub id: i64,
    /// Some(hostname) = SNI mode. None = port mode.
    pub sni_hostname: Option<String>,
    /// Port mode: the public port.
    pub public_port: Option<u16>,
    pub target_ip: String,
    pub target_port: u16,
    /// LAN address of the node running the container (for the /32 route).
    pub node_lan_ip: Option<String>,
    /// Allowed source CIDRs. EMPTY MEANS ANY SOURCE — the caller only passes
    /// an empty list for an exposure that is explicitly public.
    pub allow: Vec<String>,
    /// Human text for descriptions on the firewall.
    pub label: String,
}

impl ExposureSpec {
    pub fn is_sni(&self) -> bool {
        self.sni_hostname.is_some()
    }
    pub fn is_public(&self) -> bool {
        self.allow.is_empty()
    }
}

/// Which edge objects exist for one exposure id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EdgeObjects {
    pub frontend: bool,
    pub backend: bool,
    pub rule: bool,
    pub alias: bool,
    pub sni_acl: bool,
    pub src_acl: bool,
    pub sni_action: bool,
}

impl EdgeObjects {
    /// Is everything this spec needs present, and nothing that would widen it?
    pub fn satisfies(&self, spec: &ExposureSpec, sni_frontend_present: bool) -> bool {
        if spec.is_sni() {
            sni_frontend_present
                && self.backend
                && self.sni_acl
                && self.sni_action
                && (self.src_acl != spec.is_public())
        } else {
            self.frontend && self.backend && self.rule && (self.alias != spec.is_public())
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct EdgeInventory {
    pub objects: BTreeMap<i64, EdgeObjects>,
    pub sni_frontend_present: bool,
}

#[async_trait]
pub trait PublicPortBackend: Send + Sync {
    /// "pfsense-haproxy" | "simulated"
    fn kind(&self) -> &'static str;

    /// Make the edge match `spec`. Idempotent.
    async fn ensure(&self, spec: &ExposureSpec) -> Result<(), BoxError>;

    /// Only the allowlist changed. Cheaper than `ensure` where the edge
    /// allows it (port mode: alias rewrite, no proxy reload).
    async fn set_allowlist(&self, spec: &ExposureSpec) -> Result<(), BoxError>;

    /// Remove every edge object of exposure `id`, whatever its mode.
    /// Tolerant of missing pieces. Ok(warnings) lists what could not be
    /// removed; an empty list means the port is closed and nothing is left.
    async fn remove(&self, id: i64) -> Result<Vec<String>, BoxError>;

    /// Everything on the edge that carries an exposure name.
    async fn inventory(&self) -> Result<EdgeInventory, BoxError>;
}

// ============= LIMITS =============

/// Connection limits and timeouts applied at the edge.
#[derive(Clone, Debug)]
pub struct EdgeLimits {
    /// Concurrent connections per port-mode exposure.
    pub max_connections: i64,
    /// Concurrent connections on the shared SNI frontend.
    pub sni_max_connections: i64,
    /// Concurrent connections from one source address.
    pub src_max_conn: i64,
    /// New connections per 10 s from one source address.
    pub src_conn_rate: i64,
    /// Idle timeout in ms, both directions. Long, so database sessions live.
    pub idle_timeout_ms: i64,
    /// false = no per-source limits (the stick-table lines are left out).
    pub per_source_limits: bool,
}

impl EdgeLimits {
    pub fn from_env() -> Self {
        let num = |k: &str, d: i64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(d)
        };
        Self {
            max_connections: num("EXPOSE_MAX_CONNECTIONS", 200),
            sni_max_connections: num("EXPOSE_SNI_MAX_CONNECTIONS", 2000),
            src_max_conn: num("EXPOSE_SRC_MAX_CONN", 50),
            src_conn_rate: num("EXPOSE_SRC_CONN_RATE", 100),
            idle_timeout_ms: num("EXPOSE_IDLE_TIMEOUT_MS", 3_600_000),
            per_source_limits: std::env::var("EXPOSE_SRC_LIMITS")
                .map(|v| v != "false")
                .unwrap_or(true),
        }
    }

    /// Lines passed through into a frontend section. Kept minimal: an invalid
    /// line here would make HAProxy refuse the whole config, which would also
    /// freeze HTTPS ingress changes. The exact text is covered by a test that
    /// runs the real `haproxy -c` when the binary is available.
    pub fn frontend_advanced(&self) -> String {
        let mut lines = vec!["option clitcpka".to_string()];
        if self.per_source_limits {
            lines.push(
                "stick-table type ip size 100k expire 10m store conn_cur,conn_rate(10s)"
                    .to_string(),
            );
            lines.push("tcp-request connection track-sc0 src".to_string());
            lines.push(format!(
                "tcp-request connection reject if {{ sc0_conn_cur gt {} }}",
                self.src_max_conn
            ));
            lines.push(format!(
                "tcp-request connection reject if {{ sc0_conn_rate gt {} }}",
                self.src_conn_rate
            ));
        }
        lines.join("\n")
    }
}

// ============= REQUEST SHAPES (pure, tested) =============

fn alias_body(name: &str, spec: &ExposureSpec) -> Value {
    json!({
        "name": name,
        "type": "network",
        "descr": format!("Nordkraft expose allowlist: {}", spec.label),
        "address": spec.allow,
        "detail": spec.allow.iter().map(|_| "allowed source").collect::<Vec<_>>(),
    })
}

fn backend_body(name: &str, limits: &EdgeLimits) -> Value {
    json!({
        "name": name,
        "balance": "roundrobin",
        // No health check on purpose: a TCP probe every few seconds shows up
        // in the tenant's logs (Postgres: "incomplete startup packet").
        "check_type": "none",
        "connection_timeout": 5000,
        "server_timeout": limits.idle_timeout_ms,
        "advanced_backend": "option srvtcpka",
    })
}

fn server_body(backend_id: i64, spec: &ExposureSpec) -> Value {
    json!({
        "parent_id": backend_id,
        "name": "container",
        "address": spec.target_ip,
        "port": spec.target_port.to_string(),
        "status": "active",
        "weight": 1,
    })
}

/// One `a_extaddr` entry. `listen` is either an interface reference such as
/// `wan_ipv4` (REST API ≥ 2.7, where `InterfaceAddressField` accepts them) or
/// a literal address, sent as `custom` + `extaddr_custom`, which every API
/// version accepts (2.6.x only knows the fixed choices custom/any_ipv4/…).
fn listen_entry(listen: &str, port: u16) -> Value {
    if listen.parse::<std::net::IpAddr>().is_ok() {
        json!({
            "extaddr": "custom",
            "extaddr_custom": listen,
            "extaddr_port": port.to_string(),
        })
    } else {
        json!({
            "extaddr": listen,
            "extaddr_port": port.to_string(),
        })
    }
}

fn port_frontend_body(name: &str, spec: &ExposureSpec, listen: &str, limits: &EdgeLimits) -> Value {
    json!({
        "name": name,
        "descr": format!("Nordkraft expose: {}", spec.label),
        "status": "active",
        "type": "tcp",
        "a_extaddr": [listen_entry(listen, spec.public_port.unwrap_or(0))],
        "backend_serverpool": name,
        "max_connections": limits.max_connections,
        "client_timeout": limits.idle_timeout_ms,
        "advanced": limits.frontend_advanced(),
    })
}

fn sni_frontend_body(listen: &str, sni_port: u16, limits: &EdgeLimits) -> Value {
    json!({
        "name": SNI_FRONTEND,
        "descr": "Nordkraft expose: shared TLS passthrough (SNI routed)",
        "status": "active",
        "type": "https",
        "a_extaddr": [listen_entry(listen, sni_port)],
        "max_connections": limits.sni_max_connections,
        "client_timeout": limits.idle_timeout_ms,
        "advanced": limits.frontend_advanced(),
    })
}

fn rule_body(descr: &str, wan: &str, source: &str, dest_ip: &str, port: u16) -> Value {
    json!({
        "type": "pass",
        "interface": [wan],
        "ipprotocol": "inet",
        "protocol": "tcp",
        "source": source,
        "destination": dest_ip,
        "destination_port": port.to_string(),
        "descr": descr,
        "disabled": false,
        "log": false,
        "top": false,
        "apply": false,
    })
}

fn sni_acl_name(name: &str) -> String {
    format!("{}_sni", name)
}
fn src_acl_name(name: &str) -> String {
    format!("{}_src", name)
}

/// The ACL condition of the routing action: SNI always, source unless public.
fn action_condition(name: &str, spec: &ExposureSpec) -> String {
    if spec.is_public() {
        sni_acl_name(name)
    } else {
        format!("{} {}", sni_acl_name(name), src_acl_name(name))
    }
}

/// First whitespace-separated token of a description — how rules are matched
/// to an exposure. Exact token, never a substring.
fn descr_token(v: &Value) -> Option<&str> {
    v.get("descr")?.as_str()?.split_whitespace().next()
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

fn id_of(v: &Value) -> Option<i64> {
    v.get("id").and_then(|x| x.as_i64())
}

fn named<'a>(list: &'a [Value], name: &str) -> Option<&'a Value> {
    list.iter().find(|v| str_field(v, "name") == Some(name))
}

fn string_list(v: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = v
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn children<'a>(parent: &'a Value, key: &str) -> &'a [Value] {
    parent
        .get(key)
        .and_then(|v| v.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

// ============= PFSENSE + HAPROXY BACKEND =============

pub struct PfSenseExposeBackend {
    client: Client,
    base_url: String,
    api_key: String,
    /// Interface name for firewall rules, e.g. "wan".
    wan_interface: String,
    /// HAProxy listen address: an interface reference such as "wan_ipv4"
    /// (REST API ≥ 2.7) or a literal public address (any version).
    listen_address: String,
    /// The public IPv4 address (rule destination).
    public_ip: String,
    sni_port: u16,
    limits: EdgeLimits,
    pfsense: Arc<dyn PfSenseClientTrait>,
    /// Serialises every write to the firewall.
    write_lock: Mutex<()>,
}

impl PfSenseExposeBackend {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        base_url: String,
        api_key: String,
        wan_interface: String,
        listen_address: String,
        public_ip: String,
        sni_port: u16,
        limits: EdgeLimits,
        pfsense: Arc<dyn PfSenseClientTrait>,
    ) -> Self {
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            wan_interface,
            listen_address,
            public_ip,
            sni_port,
            limits,
            pfsense,
            write_lock: Mutex::new(()),
        }
    }

    // ----- HTTP -----

    async fn call(
        &self,
        method: reqwest::Method,
        endpoint: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, BoxError> {
        let url = format!("{}{}", self.base_url, endpoint);
        let mut req = self
            .client
            .request(method.clone(), &url)
            .header("X-API-Key", &self.api_key)
            .timeout(Duration::from_secs(45));
        if !query.is_empty() {
            req = req.query(query);
        }
        if let Some(b) = body {
            debug!("pfSense {} {} {}", method, endpoint, b);
            req = req.json(b);
        }
        let resp = crate::services::edge_health::watch(req.send().await)?;
        let status = resp.status();
        let text = resp.text().await?;
        let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !status.is_success() {
            let message = parsed
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or(text.as_str());
            return Err(format!(
                "pfSense API {} {}: {} {}",
                method,
                endpoint,
                status.as_u16(),
                message.chars().take(300).collect::<String>()
            )
            .into());
        }
        Ok(parsed.get("data").cloned().unwrap_or(Value::Null))
    }

    async fn list(&self, endpoint: &str) -> Result<Vec<Value>, BoxError> {
        let data = self.call(reqwest::Method::GET, endpoint, &[], None).await?;
        Ok(data.as_array().cloned().unwrap_or_default())
    }

    async fn post(&self, endpoint: &str, body: &Value) -> Result<Value, BoxError> {
        self.call(reqwest::Method::POST, endpoint, &[], Some(body))
            .await
    }

    async fn patch(&self, endpoint: &str, body: &Value) -> Result<Value, BoxError> {
        self.call(reqwest::Method::PATCH, endpoint, &[], Some(body))
            .await
    }

    async fn delete(&self, endpoint: &str, query: &[(&str, String)]) -> Result<(), BoxError> {
        self.call(reqwest::Method::DELETE, endpoint, query, None)
            .await
            .map(|_| ())
    }

    async fn apply_haproxy(&self) -> Result<(), BoxError> {
        self.call(
            reqwest::Method::POST,
            "/api/v2/services/haproxy/apply",
            &[],
            None,
        )
        .await
        .map(|_| ())
    }

    async fn apply_firewall(&self) -> Result<(), BoxError> {
        self.call(reqwest::Method::POST, "/api/v2/firewall/apply", &[], None)
            .await
            .map(|_| ())
    }

    // ----- pieces of ensure (each returns whether it changed anything) -----

    async fn ensure_route(&self, spec: &ExposureSpec) {
        // IPv4 only, and only when we know which node holds the container.
        // Same behaviour as HTTPS ingress: a failure is logged, not fatal —
        // the route may already exist under another description.
        if spec.target_ip.contains(':') {
            return;
        }
        if let Some(node_ip) = &spec.node_lan_ip {
            if let Err(e) = self
                .pfsense
                .add_static_route(
                    &format!("{}/32", spec.target_ip),
                    node_ip,
                    &format!("expose {}", spec.label),
                )
                .await
            {
                warn!(
                    "{}: static route for {} not created: {}",
                    object_name(spec.id),
                    spec.target_ip,
                    e
                );
            }
        }
    }

    async fn ensure_alias(&self, name: &str, spec: &ExposureSpec) -> Result<bool, BoxError> {
        let aliases = self.list("/api/v2/firewall/aliases").await?;
        let mut want = spec.allow.clone();
        want.sort();
        match named(&aliases, name) {
            Some(existing) => {
                if string_list(existing.get("address")) == want {
                    return Ok(false);
                }
                let id = id_of(existing).ok_or("alias without id")?;
                self.patch(
                    "/api/v2/firewall/alias",
                    &json!({
                        "id": id,
                        "address": want,
                        "detail": want.iter().map(|_| "allowed source").collect::<Vec<_>>(),
                    }),
                )
                .await?;
                Ok(true)
            }
            None => {
                self.post("/api/v2/firewall/alias", &alias_body(name, spec))
                    .await?;
                Ok(true)
            }
        }
    }

    async fn delete_alias(&self, name: &str) -> Result<bool, BoxError> {
        let aliases = self.list("/api/v2/firewall/aliases").await?;
        match named(&aliases, name).and_then(id_of) {
            Some(id) => {
                self.delete("/api/v2/firewall/alias", &[("id", id.to_string())])
                    .await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn ensure_backend(&self, name: &str, spec: &ExposureSpec) -> Result<bool, BoxError> {
        let backends = self.list("/api/v2/services/haproxy/backends").await?;
        let want_port = spec.target_port.to_string();
        match named(&backends, name) {
            Some(existing) => {
                let backend_id = id_of(existing).ok_or("backend without id")?;
                match children(existing, "servers").first() {
                    Some(server) => {
                        let same = str_field(server, "address") == Some(spec.target_ip.as_str())
                            && server
                                .get("port")
                                .map(|p| p.to_string().trim_matches('"').to_string())
                                .as_deref()
                                == Some(want_port.as_str());
                        if same {
                            return Ok(false);
                        }
                        let server_id = id_of(server).ok_or("server without id")?;
                        self.patch(
                            "/api/v2/services/haproxy/backend/server",
                            &json!({
                                "parent_id": backend_id,
                                "id": server_id,
                                "address": spec.target_ip,
                                "port": want_port,
                            }),
                        )
                        .await?;
                        Ok(true)
                    }
                    None => {
                        self.post(
                            "/api/v2/services/haproxy/backend/server",
                            &server_body(backend_id, spec),
                        )
                        .await?;
                        Ok(true)
                    }
                }
            }
            None => {
                let created = self
                    .post(
                        "/api/v2/services/haproxy/backend",
                        &backend_body(name, &self.limits),
                    )
                    .await?;
                let backend_id = id_of(&created).ok_or("no backend id in response")?;
                self.post(
                    "/api/v2/services/haproxy/backend/server",
                    &server_body(backend_id, spec),
                )
                .await?;
                Ok(true)
            }
        }
    }

    async fn ensure_port_frontend(
        &self,
        name: &str,
        spec: &ExposureSpec,
    ) -> Result<bool, BoxError> {
        let frontends = self.list("/api/v2/services/haproxy/frontends").await?;
        let body = port_frontend_body(name, spec, &self.listen_address, &self.limits);
        match named(&frontends, name) {
            Some(existing) => {
                let want_port = spec.public_port.unwrap_or(0).to_string();
                let listening = children(existing, "a_extaddr").iter().any(|a| {
                    a.get("extaddr_port")
                        .map(|p| p.to_string().trim_matches('"').to_string())
                        .as_deref()
                        == Some(want_port.as_str())
                });
                let same = listening
                    && str_field(existing, "backend_serverpool") == Some(name)
                    && str_field(existing, "status") == Some("active")
                    && str_field(existing, "type") == Some("tcp");
                if same {
                    return Ok(false);
                }
                let id = id_of(existing).ok_or("frontend without id")?;
                let mut patch = body;
                patch["id"] = json!(id);
                self.patch("/api/v2/services/haproxy/frontend", &patch)
                    .await?;
                Ok(true)
            }
            None => {
                self.post("/api/v2/services/haproxy/frontend", &body)
                    .await?;
                Ok(true)
            }
        }
    }

    /// Create or correct a WAN pass rule identified by its description token.
    async fn ensure_rule(
        &self,
        token: &str,
        label: &str,
        source: &str,
        port: u16,
    ) -> Result<bool, BoxError> {
        let rules = self.list("/api/v2/firewall/rules").await?;
        let want_port = port.to_string();
        match rules.iter().find(|r| descr_token(r) == Some(token)) {
            Some(existing) => {
                let same = str_field(existing, "source") == Some(source)
                    && str_field(existing, "destination") == Some(self.public_ip.as_str())
                    && existing
                        .get("destination_port")
                        .map(|p| p.to_string().trim_matches('"').to_string())
                        .as_deref()
                        == Some(want_port.as_str())
                    && existing.get("disabled").and_then(|d| d.as_bool()) != Some(true);
                if same {
                    return Ok(false);
                }
                let id = id_of(existing).ok_or("rule without id")?;
                self.patch(
                    "/api/v2/firewall/rule",
                    &json!({
                        "id": id,
                        "source": source,
                        "destination": self.public_ip,
                        "destination_port": want_port,
                        "disabled": false,
                    }),
                )
                .await?;
                Ok(true)
            }
            None => {
                self.post(
                    "/api/v2/firewall/rule",
                    &rule_body(
                        &format!("{} {}", token, label),
                        &self.wan_interface,
                        source,
                        &self.public_ip,
                        port,
                    ),
                )
                .await?;
                Ok(true)
            }
        }
    }

    async fn delete_rule(&self, token: &str) -> Result<bool, BoxError> {
        let mut deleted = false;
        // A token should match one rule; loop so a duplicate left by a crash
        // is cleaned up too. Re-read each time: ids shift after a delete.
        for _ in 0..8 {
            let rules = self.list("/api/v2/firewall/rules").await?;
            match rules
                .iter()
                .find(|r| descr_token(r) == Some(token))
                .and_then(id_of)
            {
                Some(id) => {
                    self.delete(
                        "/api/v2/firewall/rule",
                        &[("id", id.to_string()), ("apply", "false".to_string())],
                    )
                    .await?;
                    deleted = true;
                }
                None => break,
            }
        }
        Ok(deleted)
    }

    async fn sni_frontend(&self) -> Result<Option<Value>, BoxError> {
        let frontends = self.list("/api/v2/services/haproxy/frontends").await?;
        Ok(named(&frontends, SNI_FRONTEND).cloned())
    }

    /// The shared SNI frontend and its (source-any) WAN rule. An existing
    /// frontend that listens on another port (EXPOSE_SNI_PORT changed since
    /// it was created) is moved, not reused: the WAN rule below follows the
    /// configured port, and the two must agree.
    async fn ensure_sni_frontend(&self) -> Result<(Value, bool), BoxError> {
        let mut changed = false;
        let frontend = match self.sni_frontend().await? {
            Some(existing) => {
                let want_port = self.sni_port.to_string();
                let listening = children(&existing, "a_extaddr").iter().any(|a| {
                    a.get("extaddr_port")
                        .map(|p| p.to_string().trim_matches('"').to_string())
                        .as_deref()
                        == Some(want_port.as_str())
                });
                if listening {
                    existing
                } else {
                    let id = id_of(&existing).ok_or("shared SNI frontend without id")?;
                    let mut patch =
                        sni_frontend_body(&self.listen_address, self.sni_port, &self.limits);
                    patch["id"] = json!(id);
                    self.patch("/api/v2/services/haproxy/frontend", &patch)
                        .await?;
                    changed = true;
                    info!(
                        "🔌 Moved shared SNI frontend {} to port {}",
                        SNI_FRONTEND, self.sni_port
                    );
                    self.sni_frontend()
                        .await?
                        .ok_or("shared SNI frontend missing right after update")?
                }
            }
            None => {
                self.post(
                    "/api/v2/services/haproxy/frontend",
                    &sni_frontend_body(&self.listen_address, self.sni_port, &self.limits),
                )
                .await?;
                changed = true;
                info!(
                    "🔌 Created shared SNI frontend {} on port {}",
                    SNI_FRONTEND, self.sni_port
                );
                self.sni_frontend()
                    .await?
                    .ok_or("shared SNI frontend missing right after creation")?
            }
        };
        if self
            .ensure_rule(
                SNI_FRONTEND,
                "shared TLS passthrough (ACLs in HAProxy)",
                "any",
                self.sni_port,
            )
            .await?
        {
            self.apply_firewall().await?;
        }
        Ok((frontend, changed))
    }

    async fn ensure_acl(
        &self,
        frontend: &Value,
        acl_name: &str,
        expression: &str,
        value: &str,
    ) -> Result<bool, BoxError> {
        let parent_id = id_of(frontend).ok_or("frontend without id")?;
        match named(children(frontend, "ha_acls"), acl_name) {
            Some(existing) => {
                if str_field(existing, "value") == Some(value)
                    && str_field(existing, "expression") == Some(expression)
                {
                    return Ok(false);
                }
                let id = id_of(existing).ok_or("acl without id")?;
                self.patch(
                    "/api/v2/services/haproxy/frontend/acl",
                    &json!({
                        "parent_id": parent_id,
                        "id": id,
                        "expression": expression,
                        "value": value,
                    }),
                )
                .await?;
                Ok(true)
            }
            None => {
                self.post(
                    "/api/v2/services/haproxy/frontend/acl",
                    &json!({
                        "parent_id": parent_id,
                        "name": acl_name,
                        "expression": expression,
                        "value": value,
                        "casesensitive": false,
                        "not": false,
                    }),
                )
                .await?;
                Ok(true)
            }
        }
    }

    async fn ensure_sni_action(
        &self,
        frontend: &Value,
        name: &str,
        spec: &ExposureSpec,
    ) -> Result<bool, BoxError> {
        let parent_id = id_of(frontend).ok_or("frontend without id")?;
        let condition = action_condition(name, spec);
        let existing = children(frontend, "a_actionitems")
            .iter()
            .find(|a| str_field(a, "backend") == Some(name));
        match existing {
            Some(a) => {
                if str_field(a, "acl") == Some(condition.as_str()) {
                    return Ok(false);
                }
                let id = id_of(a).ok_or("action without id")?;
                self.patch(
                    "/api/v2/services/haproxy/frontend/action",
                    &json!({ "parent_id": parent_id, "id": id, "acl": condition }),
                )
                .await?;
                Ok(true)
            }
            None => {
                self.post(
                    "/api/v2/services/haproxy/frontend/action",
                    &json!({
                        "parent_id": parent_id,
                        "action": "use_backend",
                        "acl": condition,
                        "backend": name,
                    }),
                )
                .await?;
                Ok(true)
            }
        }
    }

    /// Delete one named child (ACL) of the SNI frontend, if present.
    async fn delete_sni_acl(&self, acl_name: &str) -> Result<bool, BoxError> {
        let Some(frontend) = self.sni_frontend().await? else {
            return Ok(false);
        };
        let parent_id = id_of(&frontend).ok_or("frontend without id")?;
        match named(children(&frontend, "ha_acls"), acl_name).and_then(id_of) {
            Some(id) => {
                self.delete(
                    "/api/v2/services/haproxy/frontend/acl",
                    &[("parent_id", parent_id.to_string()), ("id", id.to_string())],
                )
                .await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn delete_sni_action(&self, name: &str) -> Result<bool, BoxError> {
        let Some(frontend) = self.sni_frontend().await? else {
            return Ok(false);
        };
        let parent_id = id_of(&frontend).ok_or("frontend without id")?;
        let id = children(&frontend, "a_actionitems")
            .iter()
            .find(|a| str_field(a, "backend") == Some(name))
            .and_then(id_of);
        match id {
            Some(id) => {
                self.delete(
                    "/api/v2/services/haproxy/frontend/action",
                    &[("parent_id", parent_id.to_string()), ("id", id.to_string())],
                )
                .await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    async fn delete_named(
        &self,
        list_endpoint: &str,
        endpoint: &str,
        name: &str,
    ) -> Result<bool, BoxError> {
        let items = self.list(list_endpoint).await?;
        match named(&items, name).and_then(id_of) {
            Some(id) => {
                self.delete(endpoint, &[("id", id.to_string())]).await?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    // ----- the two modes -----

    async fn ensure_port_mode(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        let name = object_name(spec.id);
        let port = spec
            .public_port
            .ok_or("port-mode exposure without a public port")?;

        // Allowlist first: the rule must never exist before what restricts it.
        let mut fw_changed = false;
        if !spec.is_public() {
            fw_changed |= self.ensure_alias(&name, spec).await?;
            if fw_changed {
                // The alias has to be loaded before a rule can reference it.
                self.apply_firewall().await?;
            }
        }

        let mut ha_changed = self.ensure_backend(&name, spec).await?;
        ha_changed |= self.ensure_port_frontend(&name, spec).await?;
        if ha_changed {
            self.apply_haproxy().await?;
        }

        let source = if spec.is_public() {
            "any"
        } else {
            name.as_str()
        };
        let mut rule_changed = self.ensure_rule(&name, &spec.label, source, port).await?;
        if spec.is_public() {
            // Now nothing references the alias any more.
            if rule_changed {
                self.apply_firewall().await?;
                rule_changed = false;
            }
            rule_changed |= self.delete_alias(&name).await?;
        }
        if rule_changed {
            self.apply_firewall().await?;
        }
        Ok(())
    }

    async fn ensure_sni_mode(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        let name = object_name(spec.id);
        let hostname = spec
            .sni_hostname
            .as_deref()
            .ok_or("SNI-mode exposure without a hostname")?;

        let (_, mut changed) = self.ensure_sni_frontend().await?;
        changed |= self.ensure_backend(&name, spec).await?;

        // Re-read after each write: the nested ids are positions.
        let frontend = self.sni_frontend().await?.ok_or("SNI frontend missing")?;
        changed |= self
            .ensure_acl(&frontend, &sni_acl_name(&name), "ssl_sni_matches", hostname)
            .await?;

        if !spec.is_public() {
            let frontend = self.sni_frontend().await?.ok_or("SNI frontend missing")?;
            changed |= self
                .ensure_acl(
                    &frontend,
                    &src_acl_name(&name),
                    "source_ip",
                    &spec.allow.join(" "),
                )
                .await?;
        }

        let frontend = self.sni_frontend().await?.ok_or("SNI frontend missing")?;
        changed |= self.ensure_sni_action(&frontend, &name, spec).await?;

        if spec.is_public() {
            // The action no longer references the source ACL: drop it.
            if changed {
                self.apply_haproxy().await?;
                changed = false;
            }
            changed |= self.delete_sni_acl(&src_acl_name(&name)).await?;
        }

        if changed {
            self.apply_haproxy().await?;
        }
        Ok(())
    }
}

#[async_trait]
impl PublicPortBackend for PfSenseExposeBackend {
    fn kind(&self) -> &'static str {
        "pfsense-haproxy"
    }

    async fn ensure(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        let _guard = self.write_lock.lock().await;
        self.ensure_route(spec).await;
        if spec.is_sni() {
            self.ensure_sni_mode(spec).await
        } else {
            self.ensure_port_mode(spec).await
        }
    }

    async fn set_allowlist(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        let _guard = self.write_lock.lock().await;
        if spec.is_sni() {
            // Lives in HAProxy: same path as ensure (one ACL patch + reload).
            return self.ensure_sni_mode(spec).await;
        }
        if spec.is_public() {
            // Switching to/from "any" touches the rule: full path.
            return self.ensure_port_mode(spec).await;
        }
        let name = object_name(spec.id);
        let alias_changed = self.ensure_alias(&name, spec).await?;
        // The rule might still say "any" (was public a moment ago).
        let port = spec
            .public_port
            .ok_or("port-mode exposure without a public port")?;
        if alias_changed {
            self.apply_firewall().await?;
        }
        if self.ensure_rule(&name, &spec.label, &name, port).await? {
            self.apply_firewall().await?;
        }
        Ok(())
    }

    async fn remove(&self, id: i64) -> Result<Vec<String>, BoxError> {
        let _guard = self.write_lock.lock().await;
        let name = object_name(id);
        let mut warnings = Vec::new();

        // 1. Close the door first: the WAN rule.
        match self.delete_rule(&name).await {
            Ok(true) => {
                if let Err(e) = self.apply_firewall().await {
                    warnings.push(format!("firewall apply: {}", e));
                }
            }
            Ok(false) => {}
            Err(e) => warnings.push(format!("firewall rule: {}", e)),
        }

        // 2. SNI routing: action → apply → ACLs → apply (the order the HTTPS
        //    ingress teardown established: never leave a dangling reference).
        match self.delete_sni_action(&name).await {
            Ok(true) => {
                if let Err(e) = self.apply_haproxy().await {
                    warnings.push(format!("haproxy apply: {}", e));
                }
            }
            Ok(false) => {}
            Err(e) => warnings.push(format!("SNI action: {}", e)),
        }
        let mut acl_deleted = false;
        for acl in [sni_acl_name(&name), src_acl_name(&name)] {
            match self.delete_sni_acl(&acl).await {
                Ok(d) => acl_deleted |= d,
                Err(e) => warnings.push(format!("SNI ACL {}: {}", acl, e)),
            }
        }
        if acl_deleted {
            if let Err(e) = self.apply_haproxy().await {
                warnings.push(format!("haproxy apply: {}", e));
            }
        }

        // 3. Port-mode frontend, then the backend both modes use.
        match self
            .delete_named(
                "/api/v2/services/haproxy/frontends",
                "/api/v2/services/haproxy/frontend",
                &name,
            )
            .await
        {
            Ok(true) => {
                if let Err(e) = self.apply_haproxy().await {
                    warnings.push(format!("haproxy apply: {}", e));
                }
            }
            Ok(false) => {}
            Err(e) => warnings.push(format!("frontend: {}", e)),
        }
        match self
            .delete_named(
                "/api/v2/services/haproxy/backends",
                "/api/v2/services/haproxy/backend",
                &name,
            )
            .await
        {
            Ok(true) => {
                if let Err(e) = self.apply_haproxy().await {
                    warnings.push(format!("haproxy apply: {}", e));
                }
            }
            Ok(false) => {}
            Err(e) => warnings.push(format!("backend: {}", e)),
        }

        // 4. The alias last: nothing may reference it when it goes.
        match self.delete_alias(&name).await {
            Ok(true) => {
                if let Err(e) = self.apply_firewall().await {
                    warnings.push(format!("firewall apply: {}", e));
                }
            }
            Ok(false) => {}
            Err(e) => warnings.push(format!("alias: {}", e)),
        }

        Ok(warnings)
    }

    async fn inventory(&self) -> Result<EdgeInventory, BoxError> {
        let frontends = self.list("/api/v2/services/haproxy/frontends").await?;
        let backends = self.list("/api/v2/services/haproxy/backends").await?;
        let aliases = self.list("/api/v2/firewall/aliases").await?;
        let rules = self.list("/api/v2/firewall/rules").await?;
        Ok(build_inventory(&frontends, &backends, &aliases, &rules))
    }
}

/// Pure: turn the four lists into "which exposure has which objects".
fn build_inventory(
    frontends: &[Value],
    backends: &[Value],
    aliases: &[Value],
    rules: &[Value],
) -> EdgeInventory {
    let mut objects: BTreeMap<i64, EdgeObjects> = BTreeMap::new();

    for f in frontends {
        if let Some(id) = str_field(f, "name").and_then(parse_object_name) {
            objects.entry(id).or_default().frontend = true;
        }
    }
    for b in backends {
        if let Some(id) = str_field(b, "name").and_then(parse_object_name) {
            objects.entry(id).or_default().backend = true;
        }
    }
    for a in aliases {
        if let Some(id) = str_field(a, "name").and_then(parse_object_name) {
            objects.entry(id).or_default().alias = true;
        }
    }
    for r in rules {
        if let Some(id) = descr_token(r).and_then(parse_object_name) {
            objects.entry(id).or_default().rule = true;
        }
    }
    let sni = named(frontends, SNI_FRONTEND);
    if let Some(sni) = sni {
        for acl in children(sni, "ha_acls") {
            let Some(n) = str_field(acl, "name") else {
                continue;
            };
            if let Some(id) = n.strip_suffix("_sni").and_then(parse_object_name) {
                objects.entry(id).or_default().sni_acl = true;
            } else if let Some(id) = n.strip_suffix("_src").and_then(parse_object_name) {
                objects.entry(id).or_default().src_acl = true;
            }
        }
        for action in children(sni, "a_actionitems") {
            if let Some(id) = str_field(action, "backend").and_then(parse_object_name) {
                objects.entry(id).or_default().sni_action = true;
            }
        }
    }
    EdgeInventory {
        objects,
        sni_frontend_present: sni.is_some(),
    }
}

// ============= SIMULATED BACKEND (dev mode / no edge) =============

/// Records what the edge would look like. Dev mode has no firewall to
/// program, but the API, quota, lifecycle and reconciler behave the same, so
/// they can be exercised in CI.
#[derive(Default)]
pub struct SimulatedExposeBackend {
    state: Mutex<BTreeMap<i64, ExposureSpec>>,
}

impl SimulatedExposeBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl PublicPortBackend for SimulatedExposeBackend {
    fn kind(&self) -> &'static str {
        "simulated"
    }

    async fn ensure(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        info!(
            "🧪 [simulated edge] ensure {} → {}:{} (allow: {})",
            object_name(spec.id),
            spec.target_ip,
            spec.target_port,
            if spec.is_public() {
                "any".to_string()
            } else {
                spec.allow.join(",")
            }
        );
        self.state.lock().await.insert(spec.id, spec.clone());
        Ok(())
    }

    async fn set_allowlist(&self, spec: &ExposureSpec) -> Result<(), BoxError> {
        self.ensure(spec).await
    }

    async fn remove(&self, id: i64) -> Result<Vec<String>, BoxError> {
        self.state.lock().await.remove(&id);
        Ok(Vec::new())
    }

    async fn inventory(&self) -> Result<EdgeInventory, BoxError> {
        let state = self.state.lock().await;
        let mut inv = EdgeInventory {
            sni_frontend_present: true,
            ..Default::default()
        };
        for (id, spec) in state.iter() {
            let o = if spec.is_sni() {
                EdgeObjects {
                    backend: true,
                    sni_acl: true,
                    sni_action: true,
                    src_acl: !spec.is_public(),
                    ..Default::default()
                }
            } else {
                EdgeObjects {
                    frontend: true,
                    backend: true,
                    rule: true,
                    alias: !spec.is_public(),
                    ..Default::default()
                }
            };
            inv.objects.insert(*id, o);
        }
        Ok(inv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port_spec(allow: &[&str]) -> ExposureSpec {
        ExposureSpec {
            id: 12,
            sni_hostname: None,
            public_port: Some(10042),
            target_ip: "172.21.5.16".into(),
            target_port: 5432,
            node_lan_ip: Some("10.0.0.36".into()),
            allow: allow.iter().map(|s| s.to_string()).collect(),
            label: "ab12cd34 pg:5432".into(),
        }
    }

    fn sni_spec(allow: &[&str]) -> ExposureSpec {
        ExposureSpec {
            sni_hostname: Some("kafka-0-ab12.tcp.example.dk".into()),
            public_port: None,
            ..port_spec(allow)
        }
    }

    fn limits() -> EdgeLimits {
        EdgeLimits {
            max_connections: 200,
            sni_max_connections: 2000,
            src_max_conn: 50,
            src_conn_rate: 100,
            idle_timeout_ms: 3_600_000,
            per_source_limits: true,
        }
    }

    // The field names below are the pfSense REST API v2 model fields
    // (HAProxyFrontend.inc, HAProxyFrontendAddress.inc, FirewallRule.inc,
    // FirewallAlias.inc). The old TCP ingress sent `mode`/`bind`/
    // `default_backend`, which that API does not have — these tests are here
    // so that cannot come back unnoticed.

    #[test]
    fn port_frontend_matches_the_api_model() {
        let b = port_frontend_body(
            "nk_exp_12",
            &port_spec(&["8.8.8.8/32"]),
            "203.0.113.1",
            &limits(),
        );
        assert_eq!(b["type"], "tcp");
        assert_eq!(b["status"], "active");
        assert_eq!(b["backend_serverpool"], "nk_exp_12");
        // A literal address goes as `custom` + `extaddr_custom`: the only shape
        // every REST API version accepts (2.6/2.7 refuse `wan_ipv4` on POST).
        assert_eq!(b["a_extaddr"][0]["extaddr"], "custom");
        assert_eq!(b["a_extaddr"][0]["extaddr_custom"], "203.0.113.1");
        assert_eq!(b["a_extaddr"][0]["extaddr_port"], "10042");
        assert_eq!(b["max_connections"], 200);
        assert_eq!(b["client_timeout"], 3_600_000);
        for gone in ["mode", "bind", "default_backend"] {
            assert!(b.get(gone).is_none(), "{gone} is not an API field");
        }
    }

    #[test]
    fn sni_frontend_has_no_default_backend() {
        let b = sni_frontend_body("203.0.113.1", 8443, &limits());
        assert_eq!(b["name"], SNI_FRONTEND);
        assert_eq!(b["type"], "https");
        assert_eq!(b["a_extaddr"][0]["extaddr"], "custom");
        assert_eq!(b["a_extaddr"][0]["extaddr_port"], "8443");
        assert!(b.get("backend_serverpool").is_none());
    }

    #[test]
    fn interface_reference_listen_address_is_passed_through() {
        // REST API ≥ 2.11 (InterfaceAddressField) takes `wan_ipv4`; an operator
        // on such a version may set EXPOSE_LISTEN_ADDRESS to it.
        let e = listen_entry("wan_ipv4", 8443);
        assert_eq!(e["extaddr"], "wan_ipv4");
        assert!(e.get("extaddr_custom").is_none());
        assert_eq!(e["extaddr_port"], "8443");
        let e = listen_entry("2001:db8::1", 10000);
        assert_eq!(e["extaddr"], "custom");
        assert_eq!(e["extaddr_custom"], "2001:db8::1");
    }

    #[test]
    fn rule_is_ipv4_tcp_from_the_alias() {
        let b = rule_body("nk_exp_12 x", "wan", "nk_exp_12", "203.0.113.1", 10042);
        assert_eq!(b["ipprotocol"], "inet");
        assert_eq!(b["protocol"], "tcp");
        assert_eq!(b["source"], "nk_exp_12");
        assert_eq!(b["destination"], "203.0.113.1");
        assert_eq!(b["destination_port"], "10042");
        assert_eq!(b["interface"][0], "wan");
        assert_eq!(b["type"], "pass");
    }

    #[test]
    fn alias_carries_exactly_the_allowlist() {
        let b = alias_body("nk_exp_12", &port_spec(&["1.2.3.0/24", "8.8.8.8/32"]));
        assert_eq!(b["type"], "network");
        assert_eq!(b["address"], json!(["1.2.3.0/24", "8.8.8.8/32"]));
        assert_eq!(b["detail"].as_array().unwrap().len(), 2);
        assert!(b["name"].as_str().unwrap().len() <= 31);
    }

    #[test]
    fn backend_and_server_shape() {
        let b = backend_body("nk_exp_12", &limits());
        assert_eq!(b["check_type"], "none");
        assert_eq!(b["server_timeout"], 3_600_000);
        let s = server_body(7, &port_spec(&[]));
        assert_eq!(s["parent_id"], 7);
        assert_eq!(s["address"], "172.21.5.16");
        assert_eq!(s["port"], "5432");
    }

    #[test]
    fn sni_action_requires_source_unless_public() {
        assert_eq!(
            action_condition("nk_exp_12", &sni_spec(&["8.8.8.8/32"])),
            "nk_exp_12_sni nk_exp_12_src"
        );
        assert_eq!(
            action_condition("nk_exp_12", &sni_spec(&[])),
            "nk_exp_12_sni"
        );
    }

    #[test]
    fn advanced_lines() {
        let a = limits().frontend_advanced();
        assert!(a.contains("option clitcpka"));
        assert!(a.contains("sc0_conn_cur gt 50"));
        assert!(a.contains("sc0_conn_rate gt 100"));
        let mut l = limits();
        l.per_source_limits = false;
        assert_eq!(l.frontend_advanced(), "option clitcpka");
    }

    /// Runs the real HAProxy config check over a config shaped like the one
    /// the pfSense package writes, when `haproxy` is installed. A typo in the
    /// advanced lines would otherwise only show up on the firewall.
    #[test]
    fn advanced_lines_pass_haproxy_config_check() {
        let Ok(out) = std::process::Command::new("haproxy").arg("-v").output() else {
            eprintln!("haproxy not installed: skipping config check");
            return;
        };
        assert!(out.status.success());
        let adv: String = limits()
            .frontend_advanced()
            .lines()
            .map(|l| format!("\t{}\n", l))
            .collect();
        let cfg = format!(
            "global\n\tmaxconn 1000\ndefaults\n\ttimeout connect 5000\n\ttimeout client 30000\n\ttimeout server 30000\n\
             frontend nk_exp_12\n\tbind 127.0.0.1:10042 name 127.0.0.1:10042\n\tmode tcp\n\tlog global\n\tmaxconn 200\n\ttimeout client 3600000\n{adv}\tdefault_backend nk_exp_12_ipvANY\n\n\
             frontend nk_sni\n\tbind 127.0.0.1:8443 name 127.0.0.1:8443\n\tmode tcp\n\tlog global\n\tmaxconn 2000\n\ttimeout client 3600000\n\ttcp-request inspect-delay 5s\n{adv}\
             \tacl nk_exp_13_sni req.ssl_sni -i kafka-0-ab12.tcp.example.dk\n\tacl nk_exp_13_src src 198.51.100.0/24 203.0.113.7/32\n\
             \ttcp-request content accept if {{ req.ssl_hello_type 1 }}\n\tuse_backend nk_exp_13_ipvANY if nk_exp_13_sni nk_exp_13_src\n\n\
             backend nk_exp_12_ipvANY\n\tmode tcp\n\ttimeout connect 5000\n\ttimeout server 3600000\n\tretries 3\n\toption srvtcpka\n\tserver container 172.21.5.16:5432 id 100 weight 1\n\n\
             backend nk_exp_13_ipvANY\n\tmode tcp\n\ttimeout connect 5000\n\ttimeout server 3600000\n\tretries 3\n\toption srvtcpka\n\tserver container 172.21.5.17:9093 id 101 weight 1\n"
        );
        let path = std::env::temp_dir().join(format!("nk-expose-{}.cfg", std::process::id()));
        std::fs::write(&path, cfg).unwrap();
        let check = std::process::Command::new("haproxy")
            .args(["-c", "-f"])
            .arg(&path)
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(
            check.status.success(),
            "haproxy rejected the config:\n{}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
    }

    #[test]
    fn inventory_matches_names_exactly() {
        let frontends = vec![
            json!({"name": "nk_exp_12", "id": 0}),
            json!({"name": "nk_exp_12x", "id": 1}),
            json!({"name": "https_frontend", "id": 2}),
            json!({"name": "nk_sni", "id": 3,
                "ha_acls": [
                    {"name": "nk_exp_13_sni"}, {"name": "nk_exp_13_src"},
                    {"name": "nk_exp_130_sni"}, {"name": "acl_host_x"}
                ],
                "a_actionitems": [{"backend": "nk_exp_13"}, {"backend": "other"}]}),
        ];
        let backends = vec![
            json!({"name": "nk_exp_12"}),
            json!({"name": "nk_exp_13"}),
            json!({"name": "ingress_https_x"}),
        ];
        let aliases = vec![json!({"name": "nk_exp_12"}), json!({"name": "nk_exp_1"})];
        let rules = vec![
            json!({"descr": "nk_exp_12 ab12cd34 pg:5432"}),
            json!({"descr": "NordKraft: something nk_exp_99"}),
            json!({"descr": "nk_sni shared"}),
        ];
        let inv = build_inventory(&frontends, &backends, &aliases, &rules);
        assert!(inv.sni_frontend_present);
        assert_eq!(
            inv.objects.keys().copied().collect::<Vec<_>>(),
            vec![1, 12, 13, 130]
        );
        let p = &inv.objects[&12];
        assert!(p.frontend && p.backend && p.alias && p.rule);
        assert!(p.satisfies(&port_spec(&["8.8.8.8/32"]), true));
        // A public exposure must NOT have a leftover alias, and vice versa.
        assert!(!p.satisfies(&port_spec(&[]), true));
        let s = &inv.objects[&13];
        assert!(s.backend && s.sni_acl && s.src_acl && s.sni_action);
        assert!(s.satisfies(&sni_spec(&["8.8.8.8/32"]), true));
        assert!(!s.satisfies(&sni_spec(&["8.8.8.8/32"]), false));
        assert!(!inv.objects[&130].satisfies(&sni_spec(&["8.8.8.8/32"]), true));
        assert!(!inv.objects.contains_key(&99));
    }

    #[tokio::test]
    async fn simulated_backend_round_trip() {
        let b = SimulatedExposeBackend::new();
        b.ensure(&port_spec(&["8.8.8.8/32"])).await.unwrap();
        let inv = b.inventory().await.unwrap();
        assert!(inv.objects[&12].satisfies(&port_spec(&["8.8.8.8/32"]), true));
        assert!(b.remove(12).await.unwrap().is_empty());
        assert!(b.inventory().await.unwrap().objects.is_empty());
    }

    // ---------- against the stateful fake of the pfSense API ----------

    use crate::services::expose_backend_fake as fake;
    use crate::services::pfsense_client::DummyPfSenseClient;

    async fn backend() -> (PfSenseExposeBackend, fake::Shared) {
        let (base, state) = fake::start().await;
        // Things that were on the firewall before us and must survive.
        {
            let mut st = state.lock().unwrap();
            st.rules
                .push(json!({"descr": "allow https", "source": "any", "destination_port": "443"}));
            st.backends
                .push(json!({"name": "ingress_https_web", "servers": []}));
            st.frontends.push(json!({
                "name": "https_frontend", "type": "http",
                "ha_acls": [{"name": "acl_host_web", "expression": "host_matches", "value": "web.example.dk"}],
                "a_actionitems": [{"action": "use_backend", "acl": "acl_host_web", "backend": "ingress_https_web"}],
            }));
            st.aliases
                .push(json!({"name": "office", "type": "network", "address": ["192.0.2.0/24"]}));
        }
        let b = PfSenseExposeBackend::new(
            reqwest::Client::new(),
            base,
            "test-key".into(),
            "wan".into(),
            "203.0.113.1".into(),
            "203.0.113.1".into(),
            8443,
            limits(),
            Arc::new(DummyPfSenseClient::new()),
        );
        (b, state)
    }

    fn spec(id: i64, port: u16, allow: &[&str]) -> ExposureSpec {
        ExposureSpec {
            id,
            public_port: Some(port),
            ..port_spec(allow)
        }
    }

    fn sni(id: i64, host: &str, allow: &[&str]) -> ExposureSpec {
        ExposureSpec {
            id,
            sni_hostname: Some(host.into()),
            public_port: None,
            ..port_spec(allow)
        }
    }

    fn foreign_objects_intact(st: &fake::FakeState) {
        assert!(st.rules.iter().any(|r| r["descr"] == "allow https"));
        assert!(st.backends.iter().any(|b| b["name"] == "ingress_https_web"));
        let f = st
            .frontends
            .iter()
            .find(|f| f["name"] == "https_frontend")
            .unwrap();
        assert_eq!(f["ha_acls"].as_array().unwrap().len(), 1);
        assert_eq!(f["a_actionitems"].as_array().unwrap().len(), 1);
        assert!(st.aliases.iter().any(|a| a["name"] == "office"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn port_mode_lifecycle_against_fake_pfsense() {
        let (b, state) = backend().await;
        let s12 = spec(12, 10042, &["198.51.100.0/24", "8.8.8.8/32"]);

        // open
        b.ensure(&s12).await.unwrap();
        {
            let st = state.lock().unwrap();
            let alias = st
                .aliases
                .iter()
                .find(|a| a["name"] == "nk_exp_12")
                .unwrap();
            assert_eq!(alias["address"], json!(["198.51.100.0/24", "8.8.8.8/32"]));
            let rule = st
                .rules
                .iter()
                .find(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_12 "))
                .unwrap();
            assert_eq!(rule["source"], "nk_exp_12");
            assert_eq!(rule["destination"], "203.0.113.1");
            assert_eq!(rule["destination_port"], "10042");
            assert_eq!(rule["ipprotocol"], "inet");
            let fe = st
                .frontends
                .iter()
                .find(|f| f["name"] == "nk_exp_12")
                .unwrap();
            assert_eq!(fe["type"], "tcp");
            assert_eq!(fe["a_extaddr"][0]["extaddr_port"], "10042");
            let be = st
                .backends
                .iter()
                .find(|x| x["name"] == "nk_exp_12")
                .unwrap();
            assert_eq!(be["servers"][0]["address"], "172.21.5.16");
            assert_eq!(be["servers"][0]["port"], "5432");
        }
        let inv = b.inventory().await.unwrap();
        assert!(inv.objects[&12].satisfies(&s12, inv.sni_frontend_present));

        // idempotent: a second ensure writes nothing
        let (writes, ha, fw) = {
            let st = state.lock().unwrap();
            (st.writes, st.haproxy_applies, st.firewall_applies)
        };
        b.ensure(&s12).await.unwrap();
        {
            let st = state.lock().unwrap();
            assert_eq!(
                (st.writes, st.haproxy_applies, st.firewall_applies),
                (writes, ha, fw)
            );
        }

        // allowlist change: alias only, HAProxy is not reloaded
        let narrowed = spec(12, 10042, &["8.8.8.8/32"]);
        b.set_allowlist(&narrowed).await.unwrap();
        {
            let st = state.lock().unwrap();
            let alias = st
                .aliases
                .iter()
                .find(|a| a["name"] == "nk_exp_12")
                .unwrap();
            assert_eq!(alias["address"], json!(["8.8.8.8/32"]));
            assert_eq!(
                st.haproxy_applies, ha,
                "allowlist change must not reload HAProxy"
            );
            assert!(st.firewall_applies > fw);
        }

        // to public: rule says any, the alias is gone
        let public = spec(12, 10042, &[]);
        b.set_allowlist(&public).await.unwrap();
        {
            let st = state.lock().unwrap();
            let rule = st
                .rules
                .iter()
                .find(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_12 "))
                .unwrap();
            assert_eq!(rule["source"], "any");
            assert!(!st.aliases.iter().any(|a| a["name"] == "nk_exp_12"));
        }
        let inv = b.inventory().await.unwrap();
        assert!(inv.objects[&12].satisfies(&public, true));
        assert!(!inv.objects[&12].satisfies(&narrowed, true));

        // and back to a list: the alias exists BEFORE the rule points at it
        b.set_allowlist(&narrowed).await.unwrap();
        {
            let st = state.lock().unwrap();
            let rule = st
                .rules
                .iter()
                .find(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_12 "))
                .unwrap();
            assert_eq!(rule["source"], "nk_exp_12");
        }

        // the container got a new address
        let moved = ExposureSpec {
            target_ip: "172.21.5.99".into(),
            ..narrowed.clone()
        };
        b.ensure(&moved).await.unwrap();
        {
            let st = state.lock().unwrap();
            let be = st
                .backends
                .iter()
                .find(|x| x["name"] == "nk_exp_12")
                .unwrap();
            assert_eq!(be["servers"].as_array().unwrap().len(), 1);
            assert_eq!(be["servers"][0]["address"], "172.21.5.99");
        }

        // close: nothing of ours is left, everything else is untouched
        assert!(b.remove(12).await.unwrap().is_empty());
        {
            let st = state.lock().unwrap();
            assert!(!st
                .rules
                .iter()
                .any(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_")));
            assert!(!st.frontends.iter().any(|f| f["name"] == "nk_exp_12"));
            assert!(!st.backends.iter().any(|f| f["name"] == "nk_exp_12"));
            assert!(!st.aliases.iter().any(|f| f["name"] == "nk_exp_12"));
            foreign_objects_intact(&st);
        }
        assert!(b.inventory().await.unwrap().objects.is_empty());
        // closing twice is fine
        assert!(b.remove(12).await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn removing_one_exposure_leaves_its_neighbours_alone() {
        // ids are positions: removing the middle one shifts everything after
        // it. Names nk_exp_1 / nk_exp_12 / nk_exp_123 also share prefixes.
        let (b, state) = backend().await;
        let specs = [
            spec(1, 10001, &["8.8.8.8/32"]),
            spec(12, 10012, &["8.8.4.4/32"]),
            spec(123, 10123, &[]),
        ];
        for s in &specs {
            b.ensure(s).await.unwrap();
        }
        assert!(b.remove(12).await.unwrap().is_empty());

        let inv = b.inventory().await.unwrap();
        assert_eq!(
            inv.objects.keys().copied().collect::<Vec<_>>(),
            vec![1, 123]
        );
        assert!(inv.objects[&1].satisfies(&specs[0], true));
        assert!(inv.objects[&123].satisfies(&specs[2], true));
        let st = state.lock().unwrap();
        let rule1 = st
            .rules
            .iter()
            .find(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_1 "))
            .unwrap();
        assert_eq!(rule1["source"], "nk_exp_1");
        assert_eq!(rule1["destination_port"], "10001");
        let rule123 = st
            .rules
            .iter()
            .find(|r| r["descr"].as_str().unwrap().starts_with("nk_exp_123 "))
            .unwrap();
        assert_eq!(rule123["source"], "any");
        assert_eq!(rule123["destination_port"], "10123");
        foreign_objects_intact(&st);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sni_mode_lifecycle_against_fake_pfsense() {
        let (b, state) = backend().await;
        let k0 = sni(
            20,
            "kafka-0.tcp.example.dk",
            &["198.51.100.0/24", "203.0.113.7/32"],
        );
        let k1 = sni(21, "kafka-1.tcp.example.dk", &[]);

        b.ensure(&k0).await.unwrap();
        b.ensure(&k1).await.unwrap();
        {
            let st = state.lock().unwrap();
            // one shared frontend, one shared WAN rule (source any)
            assert_eq!(
                st.frontends
                    .iter()
                    .filter(|f| f["name"] == SNI_FRONTEND)
                    .count(),
                1
            );
            let shared: Vec<_> = st
                .rules
                .iter()
                .filter(|r| r["descr"].as_str().unwrap().starts_with("nk_sni "))
                .collect();
            assert_eq!(shared.len(), 1);
            assert_eq!(shared[0]["source"], "any");
            assert_eq!(shared[0]["destination_port"], "8443");

            let fe = st
                .frontends
                .iter()
                .find(|f| f["name"] == SNI_FRONTEND)
                .unwrap();
            assert_eq!(fe["type"], "https");
            assert!(fe.get("backend_serverpool").is_none(), "no default backend");
            let acl = |n: &str| {
                fe["ha_acls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["name"] == n)
                    .cloned()
            };
            assert_eq!(
                acl("nk_exp_20_sni").unwrap()["expression"],
                "ssl_sni_matches"
            );
            assert_eq!(
                acl("nk_exp_20_sni").unwrap()["value"],
                "kafka-0.tcp.example.dk"
            );
            assert_eq!(acl("nk_exp_20_src").unwrap()["expression"], "source_ip");
            assert_eq!(
                acl("nk_exp_20_src").unwrap()["value"],
                "198.51.100.0/24 203.0.113.7/32"
            );
            assert!(acl("nk_exp_21_src").is_none(), "public: no source ACL");
            let action = |be: &str| {
                fe["a_actionitems"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|a| a["backend"] == be)
                    .cloned()
                    .unwrap()
            };
            assert_eq!(action("nk_exp_20")["acl"], "nk_exp_20_sni nk_exp_20_src");
            assert_eq!(action("nk_exp_21")["acl"], "nk_exp_21_sni");
            // no per-exposure firewall objects in SNI mode
            assert!(!st
                .aliases
                .iter()
                .any(|a| a["name"].as_str().unwrap().starts_with("nk_exp_")));
        }
        let inv = b.inventory().await.unwrap();
        assert!(inv.objects[&20].satisfies(&k0, inv.sni_frontend_present));
        assert!(inv.objects[&21].satisfies(&k1, inv.sni_frontend_present));

        // idempotent
        let writes = state.lock().unwrap().writes;
        b.ensure(&k0).await.unwrap();
        assert_eq!(state.lock().unwrap().writes, writes);

        // allowlist change: the ACL value is patched in place
        let k0b = sni(20, "kafka-0.tcp.example.dk", &["203.0.113.7/32"]);
        b.set_allowlist(&k0b).await.unwrap();
        // k0 → public: action first, then the source ACL goes
        let k0p = sni(20, "kafka-0.tcp.example.dk", &[]);
        b.set_allowlist(&k0p).await.unwrap();
        {
            let st = state.lock().unwrap();
            let fe = st
                .frontends
                .iter()
                .find(|f| f["name"] == SNI_FRONTEND)
                .unwrap();
            assert!(!fe["ha_acls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["name"] == "nk_exp_20_src"));
            let a = fe["a_actionitems"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["backend"] == "nk_exp_20")
                .unwrap();
            assert_eq!(a["acl"], "nk_exp_20_sni");
        }
        // k1 public → list
        let k1l = sni(21, "kafka-1.tcp.example.dk", &["8.8.8.8/32"]);
        b.set_allowlist(&k1l).await.unwrap();
        let inv = b.inventory().await.unwrap();
        assert!(inv.objects[&21].satisfies(&k1l, true));

        // close one: the other keeps working, the shared frontend stays
        assert!(b.remove(20).await.unwrap().is_empty());
        let inv = b.inventory().await.unwrap();
        assert!(!inv.objects.contains_key(&20));
        assert!(inv.objects[&21].satisfies(&k1l, true));
        assert!(inv.sni_frontend_present);
        assert!(b.remove(21).await.unwrap().is_empty());
        let st = state.lock().unwrap();
        let fe = st
            .frontends
            .iter()
            .find(|f| f["name"] == SNI_FRONTEND)
            .unwrap();
        assert!(fe["ha_acls"].as_array().unwrap().is_empty());
        assert!(fe["a_actionitems"].as_array().unwrap().is_empty());
        assert!(!st
            .backends
            .iter()
            .any(|x| x["name"].as_str().unwrap().starts_with("nk_exp_")));
        foreign_objects_intact(&st);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_api_refuses_the_old_frontend_shape() {
        // What `ingress enable --mode tcp` used to send. Kept as a test so
        // the reason that path never worked stays on record.
        let (base, _state) = fake::start().await;
        let resp = reqwest::Client::new()
            .post(format!("{}/api/v2/services/haproxy/frontend", base))
            .json(&json!({"name": "fe_tcp_x", "mode": "tcp", "bind": "0.0.0.0:10000", "default_backend": "b"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 400);
    }
}
