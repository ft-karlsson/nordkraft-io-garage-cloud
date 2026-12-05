//! "A newer nordkraft exists": looked up against the GitHub releases API at
//! most once a day, cached in `~/.nordkraft/update-check.json`, never on the
//! critical path. `main()` starts the check before the command runs and asks
//! for the answer after it, waiting only a moment; a lookup that is not done
//! by then is dropped and tried again next time. Nothing here prints.
//!
//! The request carries no account data, only the generic client name. Set
//! `NORDKRAFT_NO_UPDATE_CHECK=1` to switch the lookup off entirely.

use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::config::get_config_dir;

pub(crate) const GITHUB_REPO: &str = "ft-karlsson/nordkraft-io-garage-cloud";
pub(crate) const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const CACHE_FILE: &str = "update-check.json";
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize, Deserialize)]
struct Cache {
    /// Unix seconds of the last successful lookup.
    checked_at: u64,
    /// Latest release tag without the `v`.
    latest_version: String,
}

/// A lookup in flight, or an answer that was already on disk.
pub(crate) enum Check {
    Cached(String),
    Pending(tokio::task::JoinHandle<Option<String>>),
}

/// Start the check. `None` when switched off by the environment.
pub(crate) fn start() -> Option<Check> {
    if std::env::var_os("NORDKRAFT_NO_UPDATE_CHECK").is_some() {
        return None;
    }
    if let Some(cache) = read_cache() {
        if now_secs().saturating_sub(cache.checked_at) < CHECK_INTERVAL.as_secs() {
            return Some(Check::Cached(cache.latest_version));
        }
    }
    Some(Check::Pending(tokio::spawn(async {
        let latest = fetch_latest_version().await?;
        record(&latest);
        Some(latest)
    })))
}

/// The newer version, if the check found one within `grace`.
pub(crate) async fn finish(check: Check, grace: Duration) -> Option<String> {
    let latest = match check {
        Check::Cached(v) => v,
        Check::Pending(handle) => tokio::time::timeout(grace, handle).await.ok()?.ok()??,
    };
    is_newer(&latest, CURRENT_VERSION).then_some(latest)
}

/// Remember a lookup result so the next day's commands stay quiet.
/// `nordkraft update` calls this too, so an explicit check resets the clock.
pub(crate) fn record(latest_version: &str) {
    let cache = Cache {
        checked_at: now_secs(),
        latest_version: latest_version.to_string(),
    };
    let dir = get_config_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    if let Ok(json) = serde_json::to_string(&cache) {
        let _ = std::fs::write(dir.join(CACHE_FILE), json);
    }
}

/// `candidate` is a strictly higher `x.y.z` than `current`. Anything that does
/// not parse as three numbers compares as "not newer", so an odd tag or a
/// local dev build never nags.
pub(crate) fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse(candidate), parse(current)) {
        (Some(c), Some(cur)) => c > cur,
        _ => false,
    }
}

fn parse(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let mut parts = v.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

async fn fetch_latest_version() -> Option<String> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
    }
    let client = reqwest::Client::builder()
        .user_agent("nordkraft-cli")
        .timeout(FETCH_TIMEOUT)
        .build()
        .ok()?;
    let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let release: Release = resp.json().await.ok()?;
    Some(release.tag_name.trim_start_matches('v').to_string())
}

fn read_cache() -> Option<Cache> {
    let text = std::fs::read_to_string(get_config_dir().join(CACHE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_compares_numerically() {
        assert!(is_newer("0.3.64", "0.3.63"));
        assert!(is_newer("0.4.0", "0.3.99"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.3.64", "0.3.63"));
        assert!(!is_newer("0.3.63", "0.3.63"));
        assert!(!is_newer("0.3.62", "0.3.63"));
        assert!(is_newer("0.3.10", "0.3.9"));
    }

    #[test]
    fn odd_tags_never_nag() {
        assert!(!is_newer("latest", "0.3.63"));
        assert!(!is_newer("0.3", "0.3.63"));
        assert!(!is_newer("0.3.64-rc1", "0.3.63"));
        assert!(!is_newer("0.3.64", "dev"));
    }
}
