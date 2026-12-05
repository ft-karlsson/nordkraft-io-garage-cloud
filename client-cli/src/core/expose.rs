//! Public TCP ports (`nordkraft expose`): open, list, change who may
//! connect, close.
//!
//! The controller answers every call with HTTP 200 and a JSON body; a body
//! with `error` is a failure. One failure is special: `needs_confirmation`
//! carries warnings the caller has to accept (opening to every address, a
//! service that ships without authentication). That is returned as a value,
//! not an error, so each presentation can decide how to ask.

use serde_json::{json, Value};

use super::aliases::resolve_alias;
use super::api::*;
use super::CoreResult;

/// What to open. `allow` and `public` are mutually exclusive; one is required.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExposeRequest {
    pub(crate) container: String,
    pub(crate) port: u16,
    pub(crate) allow: Vec<String>,
    pub(crate) public: bool,
    pub(crate) sni: bool,
    pub(crate) name: Option<String>,
    pub(crate) hostname: Option<String>,
    pub(crate) ttl_seconds: Option<i64>,
    pub(crate) confirm: bool,
    pub(crate) dry_run: bool,
}

/// How the allowlist of an existing exposure should change.
#[derive(Debug, Clone, Default)]
pub(crate) struct AllowChange {
    pub(crate) add: Vec<String>,
    pub(crate) remove: Vec<String>,
    pub(crate) set: Option<Vec<String>>,
    pub(crate) public: Option<bool>,
    pub(crate) confirm: bool,
}

pub(crate) enum Outcome {
    /// The controller's reply.
    Done(Value),
    /// Nothing was changed: these warnings must be accepted first.
    NeedsConfirmation(Vec<String>),
}

/// Turn a 200-with-error body into Err, and a confirmation request into
/// `Outcome::NeedsConfirmation`. DNS instructions for an own hostname are
/// folded into the error text so every presentation shows them.
fn interpret(body: Value) -> CoreResult<Outcome> {
    if body.get("needs_confirmation").and_then(|v| v.as_bool()) == Some(true)
        && body.get("dry_run").is_none()
    {
        let warnings = body
            .get("warnings")
            .and_then(|w| w.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        return Ok(Outcome::NeedsConfirmation(warnings));
    }
    if let Some(error) = body.get("error").and_then(|v| v.as_str()) {
        let mut msg = error.to_string();
        if let Some(dns) = body.get("dns_instructions") {
            let field = |k: &str| dns.get(k).and_then(|v| v.as_str()).unwrap_or("?");
            msg.push_str(&format!(
                "\n\n  TXT  {}  =  {}\n  A    {}  =  {}  ({})",
                field("txt_record_name"),
                field("txt_record_value"),
                field("a_record_name"),
                field("a_record_value"),
                field("cname_alternative"),
            ));
        }
        if let Some(still) = body.get("still_closing") {
            msg.push_str(&format!("\n{}", still));
        }
        return Err(msg.into());
    }
    Ok(Outcome::Done(body))
}

async fn read(response: reqwest::Response) -> CoreResult<Value> {
    let status = response.status();
    let text = response.text().await?;
    serde_json::from_str::<Value>(&text).map_err(|_| {
        if status.as_u16() == 404 {
            "This controller does not support public ports yet (it answers 404 for /expose). \
             It needs container-api 0.3.62 or later."
                .into()
        } else {
            format!(
                "Unexpected reply from the controller ({}): {}",
                status, text
            )
            .into()
        }
    })
}

/// `POST /expose`.
pub(crate) async fn add(req: &ExposeRequest) -> CoreResult<Outcome> {
    let client = create_client()?;
    let body = json!({
        "container": resolve_alias(&req.container),
        "port": req.port,
        "allow": req.allow,
        "public": req.public,
        "sni": req.sni,
        "name": req.name,
        "hostname": req.hostname,
        "ttl_seconds": req.ttl_seconds,
        "confirm": req.confirm,
        "dry_run": req.dry_run,
    });
    let url = format!("{}/expose", *API_BASE_URL);
    let response = client.post(&url).json(&body).send().await?;
    interpret(read(response).await?)
}

/// `GET /expose` or `GET /expose/{container}`.
pub(crate) async fn list(container: Option<&str>) -> CoreResult<Value> {
    let client = create_client()?;
    let url = match container {
        Some(c) => format!(
            "{}/expose/{}",
            *API_BASE_URL,
            crate::stream::urlencode(&resolve_alias(c))
        ),
        None => format!("{}/expose", *API_BASE_URL),
    };
    let response = client.get(&url).send().await?;
    match interpret(read(response).await?)? {
        Outcome::Done(v) => Ok(v),
        Outcome::NeedsConfirmation(_) => Err("unexpected confirmation request".into()),
    }
}

/// `PATCH /expose/{container}/{port}`.
pub(crate) async fn allow(container: &str, port: u16, change: &AllowChange) -> CoreResult<Outcome> {
    let client = create_client()?;
    let url = format!(
        "{}/expose/{}/{}",
        *API_BASE_URL,
        crate::stream::urlencode(&resolve_alias(container)),
        port
    );
    let body = json!({
        "add": change.add,
        "remove": change.remove,
        "set": change.set,
        "public": change.public,
        "confirm": change.confirm,
    });
    let response = client.patch(&url).json(&body).send().await?;
    interpret(read(response).await?)
}

/// `DELETE /expose/{container}[?port=]`. No port = every port of the container.
pub(crate) async fn remove(container: &str, port: Option<u16>) -> CoreResult<Value> {
    let client = create_client()?;
    let mut url = format!(
        "{}/expose/{}",
        *API_BASE_URL,
        crate::stream::urlencode(&resolve_alias(container))
    );
    if let Some(p) = port {
        url.push_str(&format!("?port={}", p));
    }
    let response = client.delete(&url).send().await?;
    match interpret(read(response).await?)? {
        Outcome::Done(v) => Ok(v),
        Outcome::NeedsConfirmation(_) => Err("unexpected confirmation request".into()),
    }
}

/// The one port to act on when the user did not name it: fine when the
/// container has exactly one exposure, an error listing them otherwise.
pub(crate) async fn only_port(container: &str) -> CoreResult<u16> {
    let listing = list(Some(container)).await?;
    let ports: Vec<u64> = listing
        .get("exposures")
        .and_then(|e| e.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| e.get("target_port").and_then(|p| p.as_u64()))
                .collect()
        })
        .unwrap_or_default();
    match ports.as_slice() {
        [] => Err(format!("{} has no public ports", container).into()),
        [one] => Ok(*one as u16),
        many => Err(format!(
            "{} has {} public ports ({}); say which with --port",
            container,
            many.len(),
            many.iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into()),
    }
}

/// `--ttl`: 30m, 24h, 7d, 2w, or plain seconds.
pub(crate) fn parse_ttl(raw: &str) -> Result<i64, String> {
    let s = raw.trim().to_ascii_lowercase();
    let (digits, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => s.split_at(i),
        None => (s.as_str(), "s"),
    };
    let n: i64 = digits
        .parse()
        .map_err(|_| format!("'{}' is not a duration (examples: 30m, 24h, 7d)", raw))?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => {
            return Err(format!(
                "'{}' is not a duration (examples: 30m, 24h, 7d)",
                raw
            ))
        }
    };
    n.checked_mul(mult)
        .filter(|v| *v > 0)
        .ok_or_else(|| format!("'{}' is not a usable duration", raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_forms() {
        assert_eq!(parse_ttl("30m"), Ok(1800));
        assert_eq!(parse_ttl("24h"), Ok(86_400));
        assert_eq!(parse_ttl("7d"), Ok(604_800));
        assert_eq!(parse_ttl("2W"), Ok(1_209_600));
        assert_eq!(parse_ttl("3600"), Ok(3600));
        assert!(parse_ttl("soon").is_err());
        assert!(parse_ttl("5y").is_err());
        assert!(parse_ttl("0h").is_err());
        assert!(parse_ttl("").is_err());
    }

    #[test]
    fn confirmation_is_not_an_error() {
        let body = json!({"error": "Confirmation required", "needs_confirmation": true, "warnings": ["a", "b"]});
        match interpret(body).unwrap() {
            Outcome::NeedsConfirmation(w) => assert_eq!(w, vec!["a", "b"]),
            _ => panic!("expected a confirmation request"),
        }
    }

    #[test]
    fn dry_run_with_warnings_is_a_result() {
        let body = json!({"dry_run": true, "needs_confirmation": true, "warnings": ["a"]});
        assert!(matches!(interpret(body).unwrap(), Outcome::Done(_)));
    }

    #[test]
    fn errors_carry_dns_instructions() {
        let body = json!({"error": "not verified", "dns_instructions": {
            "txt_record_name": "_nordkraft-challenge.db.x.dk", "txt_record_value": "nk-verify=abc",
            "a_record_name": "db.x.dk", "a_record_value": "203.0.113.1", "cname_alternative": "or a CNAME"}});
        let msg = match interpret(body) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected an error"),
        };
        assert!(msg.contains("nk-verify=abc") && msg.contains("203.0.113.1"));
    }
}
