// src/services/expose_backend_fake.rs  (tests only)
//
// A small stand-in for the pfSense REST API v2, for the endpoints the expose
// backend uses. It is not a mock that records calls: it keeps state and
// behaves like the real thing where that matters for correctness —
//
//   - ids are array positions and shift down when an earlier item is deleted
//   - required fields and choices follow the API models (a frontend without
//     `type` or `a_extaddr` is refused, as the real API does)
//   - references are enforced: an alias in use by a rule, an ACL in use by an
//     action, a backend in use by a frontend cannot be deleted
//   - HAProxy "apply" fails when the staged config has a dangling reference
//
// so the ordering and re-reading discipline in expose_backend.rs is actually
// exercised. It cannot prove the real firewall accepts the requests; the
// field names are taken from the API package source, and the remaining risk
// is called out in setup/EXPOSE.md.

use rocket::serde::json::Json;
use rocket::{Build, Rocket, State};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct FakeState {
    pub aliases: Vec<Value>,
    pub rules: Vec<Value>,
    pub frontends: Vec<Value>,
    pub backends: Vec<Value>,
    pub haproxy_applies: usize,
    pub firewall_applies: usize,
    pub writes: usize,
}

pub type Shared = Arc<Mutex<FakeState>>;

type Reply = (rocket::http::Status, Json<Value>);

fn ok(data: Value) -> Reply {
    (
        rocket::http::Status::Ok,
        Json(
            json!({"code": 200, "status": "ok", "response_id": "SUCCESS", "message": "", "data": data}),
        ),
    )
}

fn bad(msg: impl Into<String>) -> Reply {
    (
        rocket::http::Status::BadRequest,
        Json(
            json!({"code": 400, "status": "bad request", "response_id": "VALIDATION", "message": msg.into(), "data": []}),
        ),
    )
}

fn with_ids(list: &[Value]) -> Value {
    Value::Array(
        list.iter()
            .enumerate()
            .map(|(i, v)| {
                let mut v = v.clone();
                v["id"] = json!(i);
                for key in ["ha_acls", "a_actionitems", "servers", "a_extaddr"] {
                    if let Some(children) = v.get_mut(key).and_then(|c| c.as_array_mut()) {
                        for (j, c) in children.iter_mut().enumerate() {
                            c["id"] = json!(j);
                            c["parent_id"] = json!(i);
                        }
                    }
                }
                v
            })
            .collect(),
    )
}

fn s<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(|x| x.as_str())
}

fn merge(into: &mut Value, from: &Value) {
    if let (Some(a), Some(b)) = (into.as_object_mut(), from.as_object()) {
        for (k, v) in b {
            if k != "id" && k != "parent_id" {
                a.insert(k.clone(), v.clone());
            }
        }
    }
}

fn source_ok(st: &FakeState, source: &str) -> bool {
    source == "any"
        || source.parse::<std::net::IpAddr>().is_ok()
        || source
            .split_once('/')
            .is_some_and(|(a, l)| a.parse::<std::net::IpAddr>().is_ok() && l.parse::<u8>().is_ok())
        || st.aliases.iter().any(|a| s(a, "name") == Some(source))
}

fn acl_names_exist(frontend: &Value, condition: &str) -> bool {
    let acls: Vec<&str> = frontend["ha_acls"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| s(x, "name")).collect())
        .unwrap_or_default();
    condition
        .split_whitespace()
        .all(|n| acls.contains(&n.trim_start_matches('!')))
}

fn haproxy_config_consistent(st: &FakeState) -> Result<(), String> {
    let backend_names: Vec<&str> = st.backends.iter().filter_map(|b| s(b, "name")).collect();
    for f in &st.frontends {
        if let Some(b) = s(f, "backend_serverpool") {
            if !backend_names.contains(&b) {
                return Err(format!("frontend {} → unknown backend {}", f["name"], b));
            }
        }
        for a in f["a_actionitems"].as_array().into_iter().flatten() {
            if let Some(b) = s(a, "backend") {
                if !backend_names.contains(&b) {
                    return Err(format!("action → unknown backend {}", b));
                }
            }
            if !acl_names_exist(f, s(a, "acl").unwrap_or("")) {
                return Err(format!("action references a missing ACL: {}", a["acl"]));
            }
        }
    }
    Ok(())
}

#[get("/<path..>")]
fn fake_get(path: PathBuf, st: &State<Shared>) -> Reply {
    let st = st.lock().unwrap();
    match path.to_str().unwrap_or("") {
        "firewall/aliases" => ok(with_ids(&st.aliases)),
        "firewall/rules" => ok(with_ids(&st.rules)),
        "services/haproxy/frontends" => ok(with_ids(&st.frontends)),
        "services/haproxy/backends" => ok(with_ids(&st.backends)),
        other => bad(format!("fake: unknown GET {}", other)),
    }
}

#[post("/<path..>", data = "<body>")]
fn fake_post(path: PathBuf, body: Option<Json<Value>>, st: &State<Shared>) -> Reply {
    let mut st = st.lock().unwrap();
    let b = body.map(|j| j.into_inner()).unwrap_or(Value::Null);
    let path = path.to_str().unwrap_or("").to_string();
    if !path.ends_with("apply") {
        st.writes += 1;
    }
    match path.as_str() {
        "firewall/apply" => {
            st.firewall_applies += 1;
            ok(json!({}))
        }
        "services/haproxy/apply" => match haproxy_config_consistent(&st) {
            Ok(()) => {
                st.haproxy_applies += 1;
                ok(json!({}))
            }
            Err(e) => bad(format!("haproxy config invalid: {}", e)),
        },
        "firewall/alias" => {
            let Some(name) = s(&b, "name") else {
                return bad("Field `name` is required.");
            };
            let valid = name.len() <= 31
                && !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.chars().next().unwrap().is_ascii_digit();
            if !valid {
                return bad("alias name invalid");
            }
            if st.aliases.iter().any(|a| s(a, "name") == Some(name)) {
                return bad("alias name must be unique");
            }
            if !matches!(s(&b, "type"), Some("host" | "network" | "port")) {
                return bad("Field `type` must be one of host, network, port");
            }
            if !b["address"].is_array() {
                return bad("Field `address` must be an array");
            }
            st.aliases.push(b.clone());
            ok(with_ids(&st.aliases)[st.aliases.len() - 1].clone())
        }
        "firewall/rule" => {
            for f in ["type", "interface", "ipprotocol", "source", "destination"] {
                if b.get(f).is_none() {
                    return bad(format!("Field `{}` is required.", f));
                }
            }
            if !b["interface"].is_array() {
                return bad("Field `interface` must be an array");
            }
            if !matches!(s(&b, "ipprotocol"), Some("inet" | "inet6" | "inet46")) {
                return bad("ipprotocol invalid");
            }
            if !source_ok(&st, s(&b, "source").unwrap_or("")) {
                return bad("Field `source` is not an address, subnet, alias or any");
            }
            let mut rule = b.clone();
            rule["tracker"] = json!(1_700_000_000 + st.writes);
            st.rules.push(rule);
            ok(with_ids(&st.rules)[st.rules.len() - 1].clone())
        }
        "services/haproxy/backend" => {
            let Some(name) = s(&b, "name") else {
                return bad("Field `name` is required.");
            };
            if st.backends.iter().any(|x| s(x, "name") == Some(name)) {
                return bad("backend name must be unique");
            }
            let mut be = b.clone();
            be["servers"] = json!([]);
            st.backends.push(be);
            ok(with_ids(&st.backends)[st.backends.len() - 1].clone())
        }
        "services/haproxy/backend/server" => {
            let Some(pid) = b["parent_id"].as_u64().map(|x| x as usize) else {
                return bad("parent_id required");
            };
            let Some(parent) = st.backends.get_mut(pid) else {
                return bad("parent backend not found");
            };
            if s(&b, "address").is_none() {
                return bad("Field `address` is required.");
            }
            let mut srv = b.clone();
            srv.as_object_mut().unwrap().remove("parent_id");
            parent["servers"].as_array_mut().unwrap().push(srv);
            ok(json!({}))
        }
        "services/haproxy/frontend" => {
            let Some(name) = s(&b, "name") else {
                return bad("Field `name` is required.");
            };
            if st.frontends.iter().any(|x| s(x, "name") == Some(name)) {
                return bad("frontend name must be unique");
            }
            // The fields the old TCP ingress sent (`mode`, `bind`) are not
            // part of the model; `type` is required.
            if !matches!(s(&b, "type"), Some("http" | "https" | "tcp")) {
                return bad("Field `type` is required and must be one of http, https, tcp.");
            }
            let addrs = b["a_extaddr"].as_array().cloned().unwrap_or_default();
            if addrs.is_empty() || addrs.iter().any(|a| s(a, "extaddr").is_none()) {
                return bad("Field `a_extaddr[].extaddr` is required.");
            }
            // HAProxyFrontendAddress (2.6.x–2.10.x): `extaddr` is a fixed choice;
            // interface references such as `wan_ipv4` are only accepted from
            // 2.11 on. `custom` needs a literal address in `extaddr_custom`.
            for a in &addrs {
                match s(a, "extaddr") {
                    Some("custom") => {
                        if !s(a, "extaddr_custom")
                            .is_some_and(|ip| ip.parse::<std::net::IpAddr>().is_ok())
                        {
                            return bad("Field `extaddr_custom` must be a valid IPv4 or IPv6 address.");
                        }
                    }
                    Some("any_ipv4" | "any_ipv6" | "localhost_ipv4" | "localhost_ipv6") => {}
                    _ => {
                        return bad(
                            "Field `a_extaddr` encountered a nested validation error: Field `extaddr` \
                             must be one of [custom, any_ipv4, any_ipv6, localhost_ipv4, localhost_ipv6]",
                        )
                    }
                }
            }
            if let Some(be) = s(&b, "backend_serverpool") {
                if !st.backends.iter().any(|x| s(x, "name") == Some(be)) {
                    return bad("backend_serverpool does not exist");
                }
            }
            let mut fe = b.clone();
            fe["ha_acls"] = json!([]);
            fe["a_actionitems"] = json!([]);
            st.frontends.push(fe);
            ok(with_ids(&st.frontends)[st.frontends.len() - 1].clone())
        }
        "services/haproxy/frontend/acl" => {
            let Some(pid) = b["parent_id"].as_u64().map(|x| x as usize) else {
                return bad("parent_id required");
            };
            let Some(parent) = st.frontends.get_mut(pid) else {
                return bad("parent frontend not found");
            };
            if s(&b, "name").is_none() || s(&b, "expression").is_none() {
                return bad("name and expression are required");
            }
            // HAProxyFrontendACL `expression` choices as of REST API 2.7.x. The
            // 2.6.x package only has the host_* / path_* ones, so SNI mode needs
            // at least 2.7.
            const EXPRESSIONS: &[&str] = &[
                "host_starts_with",
                "host_ends_with",
                "host_matches",
                "host_regex",
                "host_contains",
                "path_starts_with",
                "path_ends_with",
                "path_matches",
                "path_regex",
                "path_contains",
                "path_dir",
                "url_parameter",
                "ssl_c_verify_code",
                "ssl_c_verify",
                "ssl_c_ca_commonname",
                "source_ip",
                "backendservercount",
                "traffic_is_http",
                "traffic_is_ssl",
                "ssl_sni_matches",
                "ssl_sni_contains",
                "ssl_sni_starts_with",
                "ssl_sni_ends_with",
                "ssl_sni_regex",
                "custom",
            ];
            if !EXPRESSIONS.contains(&s(&b, "expression").unwrap_or("")) {
                return bad("Field `expression` must be one of the HAProxyFrontendACL choices");
            }
            let mut acl = b.clone();
            acl.as_object_mut().unwrap().remove("parent_id");
            parent["ha_acls"].as_array_mut().unwrap().push(acl);
            ok(json!({}))
        }
        "services/haproxy/frontend/action" => {
            let Some(pid) = b["parent_id"].as_u64().map(|x| x as usize) else {
                return bad("parent_id required");
            };
            let backend_exists = s(&b, "backend")
                .is_some_and(|be| st.backends.iter().any(|x| s(x, "name") == Some(be)));
            let Some(parent) = st.frontends.get_mut(pid) else {
                return bad("parent frontend not found");
            };
            if s(&b, "action") != Some("use_backend") || !backend_exists {
                return bad("action/backend invalid");
            }
            if !acl_names_exist(parent, s(&b, "acl").unwrap_or("")) {
                return bad("acl does not exist on this frontend");
            }
            let mut action = b.clone();
            action.as_object_mut().unwrap().remove("parent_id");
            parent["a_actionitems"].as_array_mut().unwrap().push(action);
            ok(json!({}))
        }
        other => bad(format!("fake: unknown POST {}", other)),
    }
}

#[patch("/<path..>", data = "<body>")]
fn fake_patch(path: PathBuf, body: Json<Value>, st: &State<Shared>) -> Reply {
    let mut st = st.lock().unwrap();
    let b = body.into_inner();
    st.writes += 1;
    let Some(id) = b["id"].as_u64().map(|x| x as usize) else {
        return bad("id required");
    };
    let pid = b["parent_id"].as_u64().map(|x| x as usize);
    match path.to_str().unwrap_or("") {
        "firewall/alias" => match st.aliases.get_mut(id) {
            Some(a) => {
                if b.get("name").is_some() {
                    return bad("alias name is not editable");
                }
                merge(a, &b);
                ok(json!({}))
            }
            None => bad("alias not found"),
        },
        "firewall/rule" => {
            if let Some(src) = s(&b, "source") {
                if !source_ok(&st, src) {
                    return bad("Field `source` is not an address, subnet, alias or any");
                }
            }
            match st.rules.get_mut(id) {
                Some(r) => {
                    merge(r, &b);
                    ok(json!({}))
                }
                None => bad("rule not found"),
            }
        }
        "services/haproxy/frontend" => match st.frontends.get_mut(id) {
            Some(f) => {
                merge(f, &b);
                ok(json!({}))
            }
            None => bad("frontend not found"),
        },
        "services/haproxy/backend/server" => {
            match pid
                .and_then(|p| st.backends.get_mut(p))
                .and_then(|be| be["servers"].as_array_mut())
                .and_then(|srv| srv.get_mut(id))
            {
                Some(srv) => {
                    merge(srv, &b);
                    ok(json!({}))
                }
                None => bad("server not found"),
            }
        }
        "services/haproxy/frontend/acl" => {
            match pid
                .and_then(|p| st.frontends.get_mut(p))
                .and_then(|f| f["ha_acls"].as_array_mut())
                .and_then(|a| a.get_mut(id))
            {
                Some(acl) => {
                    merge(acl, &b);
                    ok(json!({}))
                }
                None => bad("acl not found"),
            }
        }
        "services/haproxy/frontend/action" => {
            let Some(frontend) = pid.and_then(|p| st.frontends.get_mut(p)) else {
                return bad("frontend not found");
            };
            if let Some(cond) = s(&b, "acl") {
                if !acl_names_exist(frontend, cond) {
                    return bad("acl does not exist on this frontend");
                }
            }
            match frontend["a_actionitems"]
                .as_array_mut()
                .and_then(|a| a.get_mut(id))
            {
                Some(action) => {
                    merge(action, &b);
                    ok(json!({}))
                }
                None => bad("action not found"),
            }
        }
        other => bad(format!("fake: unknown PATCH {}", other)),
    }
}

#[delete("/<path..>?<id>&<parent_id>&<apply>")]
fn fake_delete(
    path: PathBuf,
    id: usize,
    parent_id: Option<usize>,
    apply: Option<String>,
    st: &State<Shared>,
) -> Reply {
    let _ = apply;
    let mut st = st.lock().unwrap();
    st.writes += 1;
    match path.to_str().unwrap_or("") {
        "firewall/alias" => {
            let Some(name) = st
                .aliases
                .get(id)
                .and_then(|a| s(a, "name"))
                .map(String::from)
            else {
                return bad("alias not found");
            };
            if st
                .rules
                .iter()
                .any(|r| s(r, "source") == Some(name.as_str()))
            {
                return bad("alias is in use by a firewall rule");
            }
            st.aliases.remove(id);
            ok(json!({}))
        }
        "firewall/rule" => {
            if id >= st.rules.len() {
                return (
                    rocket::http::Status::NotFound,
                    Json(json!({"code": 404, "message": "rule not found"})),
                );
            }
            st.rules.remove(id);
            ok(json!({}))
        }
        "services/haproxy/frontend" => {
            if id >= st.frontends.len() {
                return bad("frontend not found");
            }
            st.frontends.remove(id);
            ok(json!({}))
        }
        "services/haproxy/backend" => {
            let Some(name) = st
                .backends
                .get(id)
                .and_then(|a| s(a, "name"))
                .map(String::from)
            else {
                return bad("backend not found");
            };
            let in_use = st.frontends.iter().any(|f| {
                s(f, "backend_serverpool") == Some(name.as_str())
                    || f["a_actionitems"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|a| s(a, "backend") == Some(name.as_str()))
            });
            if in_use {
                return bad("backend is in use by a frontend");
            }
            st.backends.remove(id);
            ok(json!({}))
        }
        "services/haproxy/frontend/acl" => {
            let Some(frontend) = parent_id.and_then(|p| st.frontends.get_mut(p)) else {
                return bad("frontend not found");
            };
            let Some(name) = frontend["ha_acls"]
                .as_array()
                .and_then(|a| a.get(id))
                .and_then(|a| s(a, "name"))
                .map(String::from)
            else {
                return bad("acl not found");
            };
            let in_use = frontend["a_actionitems"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|a| {
                    s(a, "acl")
                        .unwrap_or("")
                        .split_whitespace()
                        .any(|n| n == name)
                });
            if in_use {
                return bad("acl is in use by an action");
            }
            frontend["ha_acls"].as_array_mut().unwrap().remove(id);
            ok(json!({}))
        }
        "services/haproxy/frontend/action" => {
            match parent_id
                .and_then(|p| st.frontends.get_mut(p))
                .and_then(|f| f["a_actionitems"].as_array_mut())
            {
                Some(actions) if id < actions.len() => {
                    actions.remove(id);
                    ok(json!({}))
                }
                _ => bad("action not found"),
            }
        }
        other => bad(format!("fake: unknown DELETE {}", other)),
    }
}

fn rocket_for(state: Shared, port: u16) -> Rocket<Build> {
    let figment = rocket::Config::figment()
        .merge(("address", "127.0.0.1"))
        .merge(("port", port))
        .merge(("log_level", "off"))
        .merge(("shutdown.ctrlc", false));
    rocket::custom(figment).manage(state).mount(
        "/api/v2",
        routes![fake_get, fake_post, fake_patch, fake_delete],
    )
}

/// Start the fake on a free local port. Returns its base URL and its state.
pub async fn start() -> (String, Shared) {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let state: Shared = Arc::new(Mutex::new(FakeState::default()));
    let rocket = rocket_for(Arc::clone(&state), port).ignite().await.unwrap();
    tokio::spawn(async move {
        let _ = rocket.launch().await;
    });
    let base = format!("http://127.0.0.1:{}", port);
    // Wait until it answers.
    let client = reqwest::Client::new();
    for _ in 0..100 {
        if client
            .get(format!("{}/api/v2/firewall/rules", base))
            .send()
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (base, state)
}
