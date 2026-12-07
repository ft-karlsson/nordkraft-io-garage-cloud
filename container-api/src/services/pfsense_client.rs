// src/services/pfsense_client.rs
//
// REST API client for pfSense firewall management.
// Compatible with pfSense REST API v2.x
//
// API Documentation: https://pfrest.org/api-docs/
//
// IMPORTANT API v2 differences from v1:
// - IDs are NOT persistent across reboots/config changes
// - Use 'tracker' field for persistent identification
// - DELETE uses query parameter: /api/v2/firewall/rule?id=X
// - Must query rules to find current ID from tracker
//
// This client manages:
// - Per-container IPv6 firewall rules
// - Static routes for IPv4 ingress (container IP → node gateway)
//
// Static routes enable HAProxy to reach container IPs (172.21.x.x)
// by routing through the node's LAN IP (e.g., 10.0.0.36).

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tracing::{debug, error, info, warn};

use crate::services::edge_health;

/// The one HTTP client configuration for everything that talks to the pfSense
/// REST API (firewall rules, HAProxy, expose). The API key sent on every
/// request can rewrite the firewall, so who receives it matters:
///
///   PFSENSE_VERIFY_SSL=true   verify the certificate (system roots)
///   PFSENSE_CA_CERT=/path.pem also trust this CA / self-signed certificate
///                             (implies verification)
///
/// Without either, verification is off (the historical default for a
/// self-signed pfSense on the management network) and a warning is logged.
pub fn build_http_client(
    verify_ssl: bool,
) -> Result<Client, Box<dyn std::error::Error + Send + Sync>> {
    let ca_path = std::env::var("PFSENSE_CA_CERT")
        .ok()
        .filter(|p| !p.is_empty());
    let mut builder = Client::builder().timeout(Duration::from_secs(30));
    match &ca_path {
        Some(path) => {
            let pem =
                std::fs::read(path).map_err(|e| format!("PFSENSE_CA_CERT {}: {}", path, e))?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .map_err(|e| format!("PFSENSE_CA_CERT {}: {}", path, e))?;
            builder = builder.add_root_certificate(cert);
        }
        None if !verify_ssl => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                warn!(
                    "⚠️ pfSense API certificate is NOT verified. Set PFSENSE_CA_CERT=/path/to/pfsense.pem \
                     (or PFSENSE_VERIFY_SSL=true) so the API key is only ever sent to the firewall."
                );
            });
            builder = builder.danger_accept_invalid_certs(true);
        }
        None => {}
    }
    Ok(builder.build()?)
}

/// Description prefix of the IPv6 pass rules of one container. The rule
/// text after it is the port (and the source, when restricted). The name is
/// followed by " (user: …) - port ", so "app" never matches "app2".
fn container_rule_prefix(container_name: &str, user_id: &str) -> String {
    format!(
        "NordKraft: {} (user: {}) - port ",
        container_name,
        &user_id[..8.min(user_id.len())]
    )
}

/// Firewall rule info returned after creation
#[derive(Debug, Clone)]
pub struct FirewallRuleInfo {
    pub rule_id: String, // Current ID (may change!)
}

/// Static route info returned after creation
#[derive(Debug, Clone)]
pub struct StaticRouteInfo {
    pub route_id: String, // Route ID for deletion
}

/// Trait for pfSense client implementations (real and dummy)
#[async_trait]
pub trait PfSenseClientTrait: Send + Sync {
    async fn add_container_rule(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>>;

    /// Same as `add_container_rule`, restricted to source CIDRs (IPv6).
    /// An empty `sources` means any source. One rule per port per source.
    async fn add_container_rule_from(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
        sources: &[String],
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>>;

    async fn remove_rule(
        &self,
        rule_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// Remove every IPv6 pass rule this client created for one container,
    /// found by DESCRIPTION, never by a stored id. Rule ids are positions in
    /// the rule list: they shift whenever any other rule is deleted, so a
    /// stored id can point at somebody else's rule. Returns how many went.
    async fn remove_rules_for_container(
        &self,
        container_name: &str,
        user_id: &str,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>>;

    // Static route methods for IPv4 ingress
    async fn add_static_route(
        &self,
        destination: &str,
        gateway: &str,
        description: &str,
    ) -> Result<StaticRouteInfo, Box<dyn std::error::Error + Send + Sync>>;

    async fn remove_static_route(
        &self,
        route_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    async fn remove_static_route_by_destination(
        &self,
        destination: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>>;

    /// One cheap call to the REST API so the edge-health tracker learns
    /// whether the firewall answers again. Only the real client does
    /// anything; the result travels through the tracker, not back here.
    async fn probe_edge(&self) {}
}

/// pfSense API v2 client
#[derive(Clone)]
pub struct PfSenseClient {
    client: Client,
    base_url: String,
    api_key: String,
    wan_interface: String,
}

/// Request to create a firewall rule (API v2 format)
#[derive(Debug, Serialize)]
struct CreateRuleRequest {
    #[serde(rename = "type")]
    rule_type: String,
    interface: Vec<String>,
    ipprotocol: String,
    protocol: String,
    source: String,
    destination: String,      // Address only - NO port here!
    destination_port: String, // Port(s) go here separately
    descr: String,
    disabled: bool,
    log: bool,
    top: bool,
    apply: bool,
}

/// Request to create a static route (API v2 format)
#[derive(Debug, Serialize)]
struct CreateStaticRouteRequest {
    network: String, // Destination network (e.g., "172.21.1.5/32")
    gateway: String, // Gateway NAME (e.g., "OPTIPLEX_GW") - NOT IP address!
    descr: String,   // Description
    disabled: bool,
}

/// REST API package version this release was verified against (2026-12-05,
/// pfSense Plus 26.07.2). Bump when a newer package has been checked.
pub const VERIFIED_RESTAPI_VERSION: &str = "v2.11.1";

/// Response from pfSense API v2
#[derive(Debug, Deserialize)]
struct PfSenseResponse {
    code: i32,
    response_id: String,
    message: String,
    data: Option<serde_json::Value>,
}

impl PfSenseClient {
    /// Create a new pfSense API v2 client
    pub fn new(
        base_url: String,
        api_key: String,
        wan_interface: String,
        verify_ssl: bool,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Self::new_with_gateway(base_url, api_key, wan_interface, verify_ssl)
    }

    /// Create a new pfSense API v2 client with custom LAN gateway
    pub fn new_with_gateway(
        base_url: String,
        api_key: String,
        wan_interface: String,
        verify_ssl: bool,
    ) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let client = build_http_client(verify_ssl)?;

        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key,
            wan_interface,
        })
    }

    /// Check if the client is configured (has credentials)
    pub fn is_configured(&self) -> bool {
        !self.api_key.is_empty()
    }

    /// Every request goes out through here: it carries the API key and its
    /// outcome feeds the edge-health tracker (see services/edge_health.rs),
    /// which pushes to the founder when the firewall has not answered for
    /// a quarter of an hour.
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, Box<dyn std::error::Error + Send + Sync>> {
        Ok(edge_health::watch(
            request.header("X-API-Key", &self.api_key).send().await,
        )?)
    }

    /// Test API connectivity
    #[allow(dead_code)]
    pub async fn test_connection(&self) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/v2/system/version", self.base_url);

        let response = self.send(self.client.get(&url)).await?;

        if response.status().is_success() {
            let body: PfSenseResponse = response.json().await?;
            info!("✅ pfSense API connected: {:?}", body.data);
            Ok(true)
        } else {
            warn!("⚠️ pfSense API connection failed: {}", response.status());
            Ok(false)
        }
    }

    /// Log which REST API package the firewall runs, once at start. Every
    /// pfSense system upgrade removes the (third-party) package, and a
    /// version other than the one this code was verified against is the
    /// first thing to check when firewall calls start failing. Never fatal.
    pub async fn log_restapi_version(&self) {
        let url = format!("{}/api/v2/system/restapi/version", self.base_url);
        let response = match self.send(self.client.get(&url)).await {
            Ok(r) => r,
            Err(e) => {
                warn!("⚠️ pfSense REST API not reachable at start: {}", e);
                return;
            }
        };
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let body: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                // The GUI answers HTML on /api/v2/* when the package is gone.
                warn!(
                    "⚠️ pfSense answered {} with a non-JSON body on /api/v2: the REST API package \
                     is probably not installed (it is removed by every pfSense upgrade)",
                    status
                );
                return;
            }
        };
        if !status.is_success() {
            warn!(
                "⚠️ pfSense REST API version check failed: {} {}",
                status,
                body.get("message").and_then(|m| m.as_str()).unwrap_or("")
            );
            return;
        }
        let data = body.get("data").cloned().unwrap_or_default();
        let current = data
            .get("current_version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let update_available = data
            .get("update_available")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if current == VERIFIED_RESTAPI_VERSION {
            info!("✅ pfSense REST API {} (verified version)", current);
        } else {
            warn!(
                "⚠️ pfSense REST API {} differs from the version this release was verified \
                 against ({}); check the schema before trusting firewall writes",
                current, VERIFIED_RESTAPI_VERSION
            );
        }
        if update_available {
            info!(
                "ℹ️ pfSense REST API update available: {}",
                data.get("latest_version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?")
            );
        }
    }

    /// Add a firewall rule for container IPv6 access
    /// Creates one rule per port (pfSense doesn't accept comma-separated ports)
    pub async fn add_container_rule(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        self.add_container_rule_from(ipv6_address, ports, container_name, user_id, &[])
            .await
    }

    /// One pass rule per port per allowed source (empty `sources` = any).
    pub async fn add_container_rule_from(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
        sources: &[String],
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        // pfSense doesn't accept comma-separated ports in destination_port
        // Create one rule per port and track all IDs/trackers
        let mut rule_ids: Vec<String> = Vec::new();
        let mut trackers: Vec<String> = Vec::new();
        let url = format!("{}/api/v2/firewall/rule", self.base_url);

        let any = ["any".to_string()];
        let sources: &[String] = if sources.is_empty() { &any } else { sources };

        // Owned pairs: one rule per port per source.
        let pairs: Vec<(i32, String)> = ports
            .iter()
            .flat_map(|p| sources.iter().map(|s| (*p, s.clone())).collect::<Vec<_>>())
            .collect();

        for (port, source) in &pairs {
            let description = format!(
                "{}{}{}",
                container_rule_prefix(container_name, user_id),
                port,
                if source == "any" {
                    String::new()
                } else {
                    format!(" from {}", source)
                }
            );

            let rule = CreateRuleRequest {
                rule_type: "pass".to_string(),
                interface: vec![self.wan_interface.clone()],
                ipprotocol: "inet6".to_string(),
                protocol: "tcp".to_string(),
                source: source.clone(),
                destination: ipv6_address.to_string(),
                destination_port: port.to_string(), // Single port only!
                descr: description.clone(),
                disabled: false,
                log: false,
                top: false,
                apply: false, // Don't apply until all rules created
            };

            debug!("Creating pfSense rule for port {}: {:?}", port, rule);

            let response = self
                .send(
                    self.client
                        .post(&url)
                        .header("Content-Type", "application/json")
                        .json(&rule),
                )
                .await?;

            let status = response.status();
            let response_text = response.text().await?;

            debug!("pfSense response status: {}", status);
            debug!("pfSense response body: {}", response_text);

            let body: PfSenseResponse = match serde_json::from_str(&response_text) {
                Ok(parsed) => parsed,
                Err(e) => {
                    error!("Failed to parse pfSense response: {}", e);
                    return Err(format!("Invalid JSON response: {}", e).into());
                }
            };

            if body.code != 200 {
                return Err(format!(
                    "Failed to create pfSense rule for port {}: {} - {} ({})",
                    port, body.code, body.message, body.response_id
                )
                .into());
            }

            // Extract rule ID and tracker
            if let Some(data) = &body.data {
                if let Some(id) = data.get("id").and_then(|t| t.as_i64()) {
                    rule_ids.push(id.to_string());
                }
                if let Some(tracker) = data.get("tracker").and_then(|t| {
                    t.as_str()
                        .map(|s| s.to_string())
                        .or_else(|| t.as_i64().map(|i| i.to_string()))
                }) {
                    trackers.push(tracker);
                }
            }
        }

        // Apply all changes at once
        self.apply_changes().await?;

        let port_str = ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");

        info!(
            "✅ Created {} pfSense rule(s) for {} → {} ports [{}]",
            rule_ids.len(),
            container_name,
            ipv6_address,
            port_str
        );

        Ok(FirewallRuleInfo {
            rule_id: rule_ids.join(","),
        })
    }

    /// See the trait: by description, highest id first, one apply.
    pub async fn remove_rules_for_container(
        &self,
        container_name: &str,
        user_id: &str,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }
        let prefix = container_rule_prefix(container_name, user_id);
        let url = format!("{}/api/v2/firewall/rules", self.base_url);
        let response = self.send(self.client.get(&url)).await?;
        if !response.status().is_success() {
            return Err(format!("Failed to list rules: {}", response.status()).into());
        }
        let body: PfSenseResponse = response.json().await?;
        let mut ids: Vec<i64> = body
            .data
            .and_then(|d| d.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter(|rule| {
                rule.get("descr")
                    .and_then(|d| d.as_str())
                    .is_some_and(|d| d.starts_with(&prefix))
            })
            .filter_map(|rule| rule.get("id").and_then(|i| i.as_i64()))
            .collect();
        // Highest first: deleting id N shifts everything above it down.
        ids.sort_by(|a, b| b.cmp(a));

        let url = format!("{}/api/v2/firewall/rule", self.base_url);
        let mut deleted = 0;
        for id in &ids {
            let response = self
                .send(
                    self.client
                        .delete(&url)
                        .query(&[("id", id.to_string().as_str()), ("apply", "false")]),
                )
                .await?;
            if response.status().is_success() {
                deleted += 1;
            } else {
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                return Err(format!("Failed to delete rule {}: {} {}", id, status, text).into());
            }
        }
        if deleted > 0 {
            self.apply_changes().await?;
            info!(
                "🗑️ Removed {} pfSense rule(s) for container {}",
                deleted, container_name
            );
        }
        Ok(deleted)
    }

    /// Find gateway name by IP address
    /// pfSense static routes require gateway NAME, not IP
    async fn find_gateway_name_by_ip(
        &self,
        ip: &str,
    ) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
        let url = format!("{}/api/v2/routing/gateways", self.base_url);

        let response = self.send(self.client.get(&url)).await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!("Failed to list gateways: {} - {}", status, text).into());
        }

        let body: PfSenseResponse = response.json().await?;

        if let Some(data) = body.data {
            if let Some(gateways) = data.as_array() {
                for gw in gateways {
                    let gw_ip = gw.get("gateway").and_then(|v| v.as_str()).unwrap_or("");
                    if gw_ip == ip {
                        if let Some(name) = gw.get("name").and_then(|v| v.as_str()) {
                            debug!("Found gateway '{}' for IP {}", name, ip);
                            return Ok(Some(name.to_string()));
                        }
                    }
                }
            }
        }

        debug!("No gateway found for IP: {}", ip);
        Ok(None)
    }

    /// Remove firewall rule(s) by ID
    /// Handles comma-separated IDs (from multi-port rule creation)
    /// IMPORTANT: Deletes in reverse order (highest ID first) to prevent ID shifting issues
    /// NOTE: ids are positions and can change. For IPv6 container rules use
    /// remove_rules_for_container (matches by description) instead.
    pub async fn remove_rule(
        &self,
        rule_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        // Handle comma-separated IDs (from multi-port creation)
        let mut ids: Vec<i64> = rule_id
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<i64>().ok())
            .collect();

        if ids.is_empty() {
            warn!("⚠️ No valid rule IDs provided to remove");
            return Ok(());
        }

        // Sort in REVERSE order (highest first) to prevent ID shifting issues
        // When you delete ID 5, rule ID 6 becomes ID 5, so delete from highest first
        ids.sort_by(|a, b| b.cmp(a));

        debug!("Deleting rules in order: {:?}", ids);

        let url = format!("{}/api/v2/firewall/rule", self.base_url);
        let mut deleted_count = 0;

        for id in &ids {
            let response = self
                .send(
                    self.client
                        .delete(&url)
                        .query(&[("id", id.to_string().as_str()), ("apply", "false")]), // Don't apply until all deleted
                )
                .await?;

            let status = response.status();
            let response_text = response.text().await?;

            debug!(
                "pfSense delete response for id {}: {} - {}",
                id, status, response_text
            );

            if status.is_success() {
                deleted_count += 1;
            } else if status.as_u16() == 404 {
                warn!("⚠️ pfSense rule {} not found (already deleted?)", id);
                // Continue with other rules
            } else {
                error!("Failed to delete rule {}: {}", id, response_text);
                // Continue trying other rules
            }
        }

        // Apply all changes at once
        if deleted_count > 0 {
            self.apply_changes().await?;
            info!("🗑️ Removed {} pfSense rule(s)", deleted_count);
        }

        Ok(())
    }

    // ============= STATIC ROUTE METHODS =============

    /// Add a static route for IPv4 container ingress
    /// Routes container IP (e.g., 172.21.1.5/32) via node's LAN IP (e.g., 10.0.0.36)
    /// NOTE: gateway param can be IP or name - if IP, we'll lookup the gateway name
    pub async fn add_static_route(
        &self,
        destination: &str,
        gateway: &str,
        description: &str,
    ) -> Result<StaticRouteInfo, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        // Check if route already exists
        if let Ok(Some(existing)) = self.find_static_route_by_destination(destination).await {
            info!(
                "Static route for {} already exists (id: {})",
                destination, existing.route_id
            );
            return Ok(existing);
        }

        // Resolve gateway IP to gateway NAME if needed
        // pfSense API requires gateway NAME, not IP address
        let gateway_name = if gateway
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
        {
            // Looks like an IP address, need to lookup gateway name
            match self.find_gateway_name_by_ip(gateway).await? {
                Some(name) => {
                    debug!("Resolved gateway IP {} to name '{}'", gateway, name);
                    name
                }
                None => {
                    return Err(format!(
                        "No gateway found for IP {}. Create a gateway in pfSense first.",
                        gateway
                    )
                    .into());
                }
            }
        } else {
            // Already a gateway name
            gateway.to_string()
        };

        let url = format!("{}/api/v2/routing/static_route", self.base_url);

        let route = CreateStaticRouteRequest {
            network: destination.to_string(),
            gateway: gateway_name.clone(),
            descr: format!("NordKraft Ingress: {}", description),
            disabled: false,
        };

        debug!("Creating pfSense static route: {:?}", route);

        let response = self
            .send(
                self.client
                    .post(&url)
                    .header("Content-Type", "application/json")
                    .json(&route),
            )
            .await?;

        let status = response.status();
        let response_text = response.text().await?;

        debug!(
            "pfSense static route response: {} - {}",
            status, response_text
        );

        let body: PfSenseResponse = match serde_json::from_str(&response_text) {
            Ok(parsed) => parsed,
            Err(e) => {
                error!("Failed to parse pfSense response: {}", e);
                return Err(format!("Invalid JSON response: {}", e).into());
            }
        };

        if body.code != 200 {
            return Err(format!(
                "Failed to create static route: {} - {} ({})",
                body.code, body.message, body.response_id
            )
            .into());
        }

        // Extract route ID from response
        let route_id = body
            .data
            .as_ref()
            .and_then(|d| d.get("id"))
            .and_then(|id| {
                id.as_i64()
                    .map(|i| i.to_string())
                    .or_else(|| id.as_str().map(|s| s.to_string()))
            })
            .unwrap_or_else(|| format!("route-{}", uuid::Uuid::new_v4()));

        info!(
            "✅ Created static route: {} → {} (id: {})",
            destination, gateway_name, route_id
        );

        // Apply routing changes
        self.apply_routing().await?;

        Ok(StaticRouteInfo { route_id })
    }

    /// Remove a static route by ID
    pub async fn remove_static_route(
        &self,
        route_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        let url = format!("{}/api/v2/routing/static_route", self.base_url);

        let response = self
            .send(
                self.client
                    .delete(&url)
                    .query(&[("id", route_id), ("apply", "true")]),
            )
            .await?;

        let status = response.status();
        let response_text = response.text().await?;

        debug!(
            "pfSense delete static route response: {} - {}",
            status, response_text
        );

        if status.is_success() {
            info!("🗑️ Removed static route: {}", route_id);
            Ok(())
        } else if status.as_u16() == 404 {
            warn!("⚠️ Static route {} not found (already deleted?)", route_id);
            Ok(())
        } else {
            Err(format!(
                "Failed to remove static route: {} - {}",
                status, response_text
            )
            .into())
        }
    }

    /// Remove a static route by destination network (safe across reboots)
    ///
    /// pfSense API v2 IDs shift on reboot/config changes, so stored IDs go stale.
    /// This method looks up the current ID by destination before deleting.
    pub async fn remove_static_route_by_destination(
        &self,
        destination: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        match self.find_static_route_by_destination(destination).await? {
            Some(route_info) => {
                info!(
                    "Found static route for {} with current id {}, removing...",
                    destination, route_info.route_id
                );
                self.remove_static_route(&route_info.route_id).await
            }
            None => {
                warn!(
                    "⚠️ No static route found for {} (already deleted?)",
                    destination
                );
                Ok(())
            }
        }
    }

    /// Find a static route by destination network
    pub async fn find_static_route_by_destination(
        &self,
        destination: &str,
    ) -> Result<Option<StaticRouteInfo>, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Ok(None);
        }

        let url = format!("{}/api/v2/routing/static_routes", self.base_url);

        let response = self.send(self.client.get(&url)).await?;

        if !response.status().is_success() {
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            return Err(format!("Failed to list static routes: {} - {}", status, text).into());
        }

        let body: PfSenseResponse = response.json().await?;

        if let Some(data) = body.data {
            if let Some(routes) = data.as_array() {
                for route in routes {
                    let network = route.get("network").and_then(|n| n.as_str());

                    if network == Some(destination) {
                        let route_id = route
                            .get("id")
                            .and_then(|id| {
                                id.as_i64()
                                    .map(|i| i.to_string())
                                    .or_else(|| id.as_str().map(|s| s.to_string()))
                            })
                            .unwrap_or_default();

                        return Ok(Some(StaticRouteInfo { route_id }));
                    }
                }
            }
        }

        Ok(None)
    }

    /// Apply pending firewall changes
    #[allow(dead_code)]
    pub async fn apply_changes(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        let url = format!("{}/api/v2/firewall/apply", self.base_url);

        let response = self.send(self.client.post(&url)).await?;

        if response.status().is_success() {
            info!("✅ Applied firewall changes");
            Ok(())
        } else {
            let text = response.text().await.unwrap_or_default();
            Err(format!("Failed to apply firewall changes: {}", text).into())
        }
    }

    /// Apply pending routing changes (static routes, gateways)
    pub async fn apply_routing(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Err("pfSense API not configured".into());
        }

        let url = format!("{}/api/v2/routing/apply", self.base_url);

        let response = self.send(self.client.post(&url)).await?;

        if response.status().is_success() {
            info!("✅ Applied routing changes");
            Ok(())
        } else {
            let text = response.text().await.unwrap_or_default();
            Err(format!("Failed to apply routing changes: {}", text).into())
        }
    }

    /// List all NordKraft-managed firewall rules
    #[allow(dead_code)]
    pub async fn list_rules(
        &self,
    ) -> Result<Vec<FirewallRuleInfo>, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Ok(vec![]);
        }

        // API v2: GET /api/v2/firewall/rules (plural)
        let url = format!("{}/api/v2/firewall/rules", self.base_url);

        let response = self.send(self.client.get(&url)).await?;

        if !response.status().is_success() {
            return Err("Failed to list pfSense rules".into());
        }

        let body: PfSenseResponse = response.json().await?;

        let rules = body
            .data
            .and_then(|d| d.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|rule| {
                let descr = rule.get("descr")?.as_str()?;

                // Only return NordKraft-managed rules
                if descr.starts_with("NordKraft:") {
                    let rule_id = rule
                        .get("id")
                        .and_then(|v| v.as_i64())
                        .map(|i| i.to_string())
                        .unwrap_or_default();

                    Some(FirewallRuleInfo { rule_id })
                } else {
                    None
                }
            })
            .collect();

        Ok(rules)
    }

    /// List all NordKraft-managed static routes
    #[allow(dead_code)]
    pub async fn list_static_routes(
        &self,
    ) -> Result<Vec<StaticRouteInfo>, Box<dyn std::error::Error + Send + Sync>> {
        if !self.is_configured() {
            return Ok(vec![]);
        }

        let url = format!("{}/api/v2/routing/static_routes", self.base_url);

        let response = self.send(self.client.get(&url)).await?;

        if !response.status().is_success() {
            return Err("Failed to list static routes".into());
        }

        let body: PfSenseResponse = response.json().await?;

        let routes = body
            .data
            .and_then(|d| d.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|route| {
                let descr = route.get("descr")?.as_str()?;

                // Only return NordKraft-managed routes
                if descr.starts_with("NordKraft") {
                    let route_id = route
                        .get("id")
                        .and_then(|v| {
                            v.as_i64()
                                .map(|i| i.to_string())
                                .or_else(|| v.as_str().map(|s| s.to_string()))
                        })
                        .unwrap_or_default();

                    Some(StaticRouteInfo { route_id })
                } else {
                    None
                }
            })
            .collect();

        Ok(routes)
    }
}

/// Dummy client for when pfSense API is disabled
pub struct DummyPfSenseClient;

impl DummyPfSenseClient {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl PfSenseClientTrait for DummyPfSenseClient {
    async fn add_container_rule(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        _user_id: &str,
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        warn!(
            "⚠️ pfSense API disabled - rule not created for {} → {} ports {:?}",
            ipv6_address, container_name, ports
        );
        warn!("   Manual firewall configuration required!");

        Ok(FirewallRuleInfo {
            rule_id: format!("manual-{}", uuid::Uuid::new_v4()),
        })
    }

    async fn add_container_rule_from(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
        _sources: &[String],
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        self.add_container_rule(ipv6_address, ports, container_name, user_id)
            .await
    }

    async fn remove_rule(
        &self,
        _rule_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        warn!("⚠️ pfSense API disabled - manual cleanup required!");
        Ok(())
    }

    async fn remove_rules_for_container(
        &self,
        container_name: &str,
        _user_id: &str,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        warn!(
            "⚠️ pfSense API disabled - manual cleanup required for {}!",
            container_name
        );
        Ok(0)
    }

    async fn add_static_route(
        &self,
        destination: &str,
        gateway: &str,
        description: &str,
    ) -> Result<StaticRouteInfo, Box<dyn std::error::Error + Send + Sync>> {
        warn!(
            "⚠️ pfSense API disabled - static route not created: {} → {} ({})",
            destination, gateway, description
        );
        warn!("   Manual route configuration required!");
        warn!("   Run: pfctl add route {} via {}", destination, gateway);

        Ok(StaticRouteInfo {
            route_id: format!("manual-{}", uuid::Uuid::new_v4()),
        })
    }

    async fn remove_static_route(
        &self,
        _route_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        warn!("⚠️ pfSense API disabled - manual route cleanup required!");
        Ok(())
    }

    async fn remove_static_route_by_destination(
        &self,
        destination: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        warn!(
            "⚠️ pfSense API disabled - manual route cleanup required for {}!",
            destination
        );
        Ok(())
    }
}

#[async_trait]
impl PfSenseClientTrait for PfSenseClient {
    async fn add_container_rule(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::add_container_rule(self, ipv6_address, ports, container_name, user_id).await
    }

    async fn add_container_rule_from(
        &self,
        ipv6_address: &str,
        ports: &[i32],
        container_name: &str,
        user_id: &str,
        sources: &[String],
    ) -> Result<FirewallRuleInfo, Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::add_container_rule_from(
            self,
            ipv6_address,
            ports,
            container_name,
            user_id,
            sources,
        )
        .await
    }

    async fn remove_rule(
        &self,
        rule_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::remove_rule(self, rule_id).await
    }

    async fn remove_rules_for_container(
        &self,
        container_name: &str,
        user_id: &str,
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::remove_rules_for_container(self, container_name, user_id).await
    }

    async fn add_static_route(
        &self,
        destination: &str,
        gateway: &str,
        description: &str,
    ) -> Result<StaticRouteInfo, Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::add_static_route(self, destination, gateway, description).await
    }

    async fn remove_static_route(
        &self,
        route_id: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::remove_static_route(self, route_id).await
    }

    async fn remove_static_route_by_destination(
        &self,
        destination: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        PfSenseClient::remove_static_route_by_destination(self, destination).await
    }

    async fn probe_edge(&self) {
        let url = format!("{}/api/v2/system/restapi/version", self.base_url);
        match self.send(self.client.get(&url)).await {
            Ok(_) => debug!("Edge health probe: pfSense answered"),
            Err(e) => debug!("Edge health probe: {}", e),
        }
    }
}

impl Default for DummyPfSenseClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn test_port_formatting() {
        let single_port = [80];
        let port_str = if single_port.len() == 1 {
            single_port[0].to_string()
        } else {
            single_port
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(port_str, "80");

        let multi_ports = [80, 443, 8080];
        let port_str = multi_ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(port_str, "80,443,8080");
    }

    #[test]
    fn container_rule_prefix_is_delimited() {
        let p = super::container_rule_prefix("app", "0123456789abcdef");
        assert_eq!(p, "NordKraft: app (user: 01234567) - port ");
        assert!("NordKraft: app (user: 01234567) - port 443 from 2a05::/32".starts_with(&p));
        assert!(!"NordKraft: app2 (user: 01234567) - port 443".starts_with(&p));
        assert!(!"NordKraft: app (user: 99999999) - port 443".starts_with(&p));
    }

    #[test]
    fn test_destination_format() {
        // Container IP with /32 for single host
        let dest = format!("{}/32", "172.21.1.5");
        assert_eq!(dest, "172.21.1.5/32");
    }
}
