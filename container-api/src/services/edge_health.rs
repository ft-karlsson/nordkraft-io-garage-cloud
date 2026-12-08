// services/edge_health.rs — "is the Netgate still answering?", with a deadline.
//
// Every call the controller makes to the pfSense REST API (firewall rules,
// HAProxy for ingress and custom domains, expose) passes its outcome through
// `watch`. The tracker here remembers when the current run of failures began
// and tells the owner of the installation (ntfy, through the signup backend like account
// deletion does) exactly twice per outage: once when calls have failed
// without a single success for longer than `ALERT_AFTER`, and once when they
// succeed again. A failed cycle, a webConfigurator restart or a short network
// blip therefore never pushes anything; it only shows in the journal as the
// warnings the call sites already log.
//
// Why: on 2026-12-06 pfSense renewed its self-signed GUI certificate with a
// new key. The controller pins that certificate (PFSENSE_CA_CERT), so every
// edge call failed for 13 hours and nobody knew until the next deploy.
//
// What counts as failure: a transport error (TLS, refused, timeout) or an
// HTTP 401/403/5xx. A 4xx about one object (a missing rule, a validation
// error) means the API answered, so it counts as success.
//
// Observations arrive when something calls the edge. The expose reconciler's
// verify cycle does that every 10 minutes, so without more an outage would
// be noticed up to 25 minutes in and a recovery only on the next call. The
// watchdog spawned from main closes that gap: while the tracker is failing,
// and only then, it probes the REST API version endpoint once a minute.
//
// The usual fix for the certificate case is to change PFSENSE_CA_CERT and
// restart container-api, which would lose the "alerted" flag and with it the
// "back" push. So the Down push also leaves a small marker file (see
// `state_path`), read again at start: the first successful call of the new
// process then sends the recovery, with the real outage duration.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

/// Continuous failure for longer than this is an outage worth a push.
pub const ALERT_AFTER: Duration = Duration::from_secs(15 * 60);

/// How often the watchdog probes the edge while the tracker is failing.
const PROBE_INTERVAL: Duration = Duration::from_secs(60);

/// What the tracker reports when an observation crosses a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    /// Calls have failed continuously for longer than the threshold.
    Down {
        down_for: Duration,
        failures: u32,
        last_error: String,
    },
    /// A call succeeded after a `Down` was reported.
    Recovered { down_for: Duration, failures: u32 },
}

#[derive(Debug, Default)]
struct State {
    first_failure: Option<Instant>,
    failures: u32,
    alerted: bool,
    last_error: Option<String>,
}

/// The debounce state machine. Pure apart from the mutex: callers pass `now`,
/// which is what the unit tests rely on.
pub struct EdgeHealth {
    threshold: Duration,
    state: Mutex<State>,
}

impl EdgeHealth {
    pub const fn new(threshold: Duration) -> Self {
        Self {
            threshold,
            state: Mutex::new(State {
                first_failure: None,
                failures: 0,
                alerted: false,
                last_error: None,
            }),
        }
    }

    /// A call failed at `now`. Returns `Down` the first time the run of
    /// failures is found to be longer than the threshold, otherwise nothing.
    pub fn failure_at(&self, error: &str, now: Instant) -> Option<Transition> {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let first = *s.first_failure.get_or_insert(now);
        s.failures = s.failures.saturating_add(1);
        s.last_error = Some(error.chars().take(300).collect());
        let down_for = now.saturating_duration_since(first);
        if !s.alerted && down_for > self.threshold {
            s.alerted = true;
            return Some(Transition::Down {
                down_for,
                failures: s.failures,
                last_error: s.last_error.clone().unwrap_or_default(),
            });
        }
        None
    }

    /// A call succeeded at `now`. Returns `Recovered` if a `Down` had been
    /// reported for the run of failures this ends; a shorter run ends quietly.
    pub fn success_at(&self, now: Instant) -> Option<Transition> {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let first = s.first_failure.take()?;
        let failures = s.failures;
        let alerted = s.alerted;
        *s = State::default();
        alerted.then(|| Transition::Recovered {
            down_for: now.saturating_duration_since(first),
            failures,
        })
    }

    /// A `Down` was pushed by an earlier process (marker on disk) and no
    /// recovery followed. Carry the outage over: the next success reports
    /// `Recovered` measured from `down_since`, and no second `Down` is sent.
    pub fn restore(&self, down_since: Instant, failures: u32, last_error: &str) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.first_failure = Some(match s.first_failure {
            Some(f) if f < down_since => f,
            _ => down_since,
        });
        s.failures = s.failures.saturating_add(failures);
        s.alerted = true;
        if s.last_error.is_none() {
            s.last_error = Some(last_error.to_string());
        }
    }

    /// True between the first failure of a run and the next success.
    pub fn is_failing(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .first_failure
            .is_some()
    }
}

// ---------------------------------------------------------------------------
// The one tracker of this process, and the plumbing around it.
// ---------------------------------------------------------------------------

static EDGE: EdgeHealth = EdgeHealth::new(ALERT_AFTER);
static NOTIFIER: OnceLock<mpsc::UnboundedSender<Transition>> = OnceLock::new();
/// Where the Down marker lives; `None` once the watchdog decided not to
/// persist (EDGE_HEALTH_STATE set but empty), unset in agents and tests.
static STATE_PATH: OnceLock<Option<PathBuf>> = OnceLock::new();

/// What a pushed `Down` leaves on disk until the recovery is pushed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub down_since_unix: u64,
    pub alerted_unix: u64,
    pub failures: u32,
    pub last_error: String,
}

/// EDGE_HEALTH_STATE=/path.json names the marker file; set but empty turns
/// persistence off. Otherwise systemd's STATE_DIRECTORY, else the working
/// directory (on the production controller that is the unit's
/// WorkingDirectory, writable by its user).
fn state_path() -> Option<PathBuf> {
    match std::env::var("EDGE_HEALTH_STATE") {
        Ok(p) if p.is_empty() => None,
        Ok(p) => Some(PathBuf::from(p)),
        Err(_) => Some(
            std::env::var("STATE_DIRECTORY")
                .ok()
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(&d).join("edge-health.json"))
                .unwrap_or_else(|| PathBuf::from("edge-health.json")),
        ),
    }
}

fn write_marker(path: &Path, m: &Marker) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(m).unwrap_or_default())?;
    std::fs::rename(&tmp, path)
}

fn read_marker(path: &Path) -> Option<Marker> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The `Instant` that corresponds to a past unix time, for `restore`.
fn instant_at_unix(unix: u64, now: Instant) -> Instant {
    let elapsed = Duration::from_secs(unix_now().saturating_sub(unix));
    now.checked_sub(elapsed).unwrap_or(now)
}

/// Read the marker an earlier process left and carry its outage into `EDGE`.
fn restore_from(path: &Path) {
    let Some(m) = read_marker(path) else { return };
    let since = instant_at_unix(m.down_since_unix, Instant::now());
    EDGE.restore(since, m.failures, &m.last_error);
    info!(
        "🧭 Edge health: outage marker from an earlier start found ({}); the 'back' push \
         follows the first successful pfSense call",
        path.display()
    );
}

fn persist(t: &Transition) {
    let Some(Some(path)) = STATE_PATH.get() else {
        return;
    };
    match t {
        Transition::Down {
            down_for,
            failures,
            last_error,
        } => {
            let m = Marker {
                down_since_unix: unix_now().saturating_sub(down_for.as_secs()),
                alerted_unix: unix_now(),
                failures: *failures,
                last_error: last_error.clone(),
            };
            if let Err(e) = write_marker(path, &m) {
                warn!(
                    "Edge health: could not write {} ({}); a restart before recovery loses the 'back' push",
                    path.display(),
                    e
                );
            }
        }
        Transition::Recovered { .. } => {
            if let Err(e) = std::fs::remove_file(path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!("Edge health: could not remove {}: {}", path.display(), e);
                }
            }
        }
    }
}

/// Whether an HTTP status from the pfSense REST API means the edge itself is
/// not working (as opposed to one request being wrong).
pub fn status_is_edge_failure(status: u16) -> bool {
    status == 401 || status == 403 || status >= 500
}

/// Pass every pfSense HTTP result through this. Transparent to the caller.
pub fn watch(
    result: Result<reqwest::Response, reqwest::Error>,
) -> Result<reqwest::Response, reqwest::Error> {
    match &result {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if status_is_edge_failure(status) {
                record_failure(&format!("HTTP {} from {}", status, resp.url()));
            } else {
                record_success();
            }
        }
        Err(e) => record_failure(&e.to_string()),
    }
    result
}

fn record_failure(error: &str) {
    let was_failing = EDGE.is_failing();
    let t = EDGE.failure_at(error, Instant::now());
    if !was_failing {
        info!(
            "🧭 Edge health: pfSense call failed; alerting if it keeps failing for {} min: {}",
            ALERT_AFTER.as_secs() / 60,
            error
        );
    }
    emit(t);
}

fn record_success() {
    emit(EDGE.success_at(Instant::now()));
}

fn emit(t: Option<Transition>) {
    let Some(t) = t else { return };
    match &t {
        Transition::Down {
            down_for,
            failures,
            last_error,
        } => warn!(
            "🚨 Edge health: pfSense calls have failed for {} ({} failures); last error: {}",
            human(*down_for),
            failures,
            last_error
        ),
        Transition::Recovered { down_for, failures } => info!(
            "✅ Edge health: pfSense answers again after {} down ({} failures)",
            human(*down_for),
            failures
        ),
    }
    persist(&t);
    match NOTIFIER.get() {
        Some(tx) => {
            if tx.send(t).is_err() {
                debug!("Edge health: notifier task gone, push not sent");
            }
        }
        None => debug!("Edge health: no notifier installed (agent or test), push not sent"),
    }
}

/// Title and body of the owner push for one transition. No personal data:
/// the error text is the firewall's, the hint is the usual fix.
pub fn message(t: &Transition) -> (String, String) {
    match t {
        Transition::Down {
            down_for,
            failures,
            last_error,
        } => (
            "Netgate edge not answering".to_string(),
            format!(
                "pfSense REST API calls have failed for {} ({} failures). Last error: {}\n\
                 If the Netgate GUI certificate changed, check /etc/nordkraft/pfsense.pem \
                 and restart container-api.",
                human(*down_for),
                failures,
                last_error
            ),
        ),
        Transition::Recovered { down_for, failures } => (
            "Netgate edge back".to_string(),
            format!(
                "pfSense REST API answers again after {} down ({} failed calls). \
                 The reconcilers catch up on their own.",
                human(*down_for),
                failures
            ),
        ),
    }
}

fn human(d: Duration) -> String {
    let m = d.as_secs() / 60;
    if m >= 60 {
        format!("{} h {} min", m / 60, m % 60)
    } else {
        format!("{} min", m)
    }
}

/// Controller only: install the push notifier and start the probe loop. The
/// probe loop sleeps while the edge is healthy and asks `pfsense` to call the
/// REST API once a minute while it is not, so the deadline and the recovery
/// are both noticed within a minute even when nothing else needs the edge.
pub fn spawn_watchdog(
    pfsense: std::sync::Arc<dyn crate::services::pfsense_client::PfSenseClientTrait>,
    mail: crate::services::mail_client::MailClient,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    if NOTIFIER.set(tx).is_err() {
        warn!("Edge health watchdog started twice; keeping the first");
        return;
    }
    let path = STATE_PATH.get_or_init(state_path);
    match path {
        Some(p) => restore_from(p),
        None => debug!("Edge health: marker persistence off (EDGE_HEALTH_STATE empty)"),
    }
    tokio::spawn(async move {
        while let Some(t) = rx.recv().await {
            let (title, body) = message(&t);
            mail.notify(&title, &body).await;
        }
    });
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(PROBE_INTERVAL).await;
            if EDGE.is_failing() {
                pfsense.probe_edge().await;
            }
        }
    });
    info!(
        "🧭 Edge health watchdog started (push after {} min of failed pfSense calls{})",
        ALERT_AFTER.as_secs() / 60,
        match path {
            Some(p) => format!(", marker {}", p.display()),
            None => String::new(),
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn one_failed_cycle_never_alerts() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        assert_eq!(h.failure_at("tls", t0), None);
        assert!(h.is_failing());
        // Recovery before the deadline is silent.
        assert_eq!(h.success_at(t0 + secs(600)), None);
        assert!(!h.is_failing());
    }

    #[test]
    fn failures_up_to_the_threshold_stay_quiet() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        assert_eq!(h.failure_at("a", t0), None);
        assert_eq!(h.failure_at("b", t0 + secs(600)), None);
        // Exactly at the threshold is not yet "longer than".
        assert_eq!(h.failure_at("c", t0 + secs(900)), None);
    }

    #[test]
    fn alerts_once_when_the_deadline_is_missed_and_carries_the_last_error() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        h.failure_at("first", t0);
        h.failure_at("second", t0 + secs(300));
        let t = h.failure_at("certificate unknown issuer", t0 + secs(960));
        assert_eq!(
            t,
            Some(Transition::Down {
                down_for: secs(960),
                failures: 3,
                last_error: "certificate unknown issuer".to_string(),
            })
        );
        // Still down an hour later: no second push.
        assert_eq!(h.failure_at("still", t0 + secs(4000)), None);
        assert_eq!(h.failure_at("still", t0 + secs(8000)), None);
    }

    #[test]
    fn recovery_after_an_alert_pushes_once_and_resets() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        h.failure_at("x", t0);
        assert!(h.failure_at("x", t0 + secs(1000)).is_some());
        assert_eq!(
            h.success_at(t0 + secs(3600)),
            Some(Transition::Recovered {
                down_for: secs(3600),
                failures: 2,
            })
        );
        assert!(!h.is_failing());
        // A second success in a row says nothing.
        assert_eq!(h.success_at(t0 + secs(3660)), None);
        // A new outage starts from zero: no alert until its own deadline.
        assert_eq!(h.failure_at("y", t0 + secs(4000)), None);
        assert_eq!(h.failure_at("y", t0 + secs(4600)), None);
        assert!(h.failure_at("y", t0 + secs(5000)).is_some());
    }

    #[test]
    fn a_single_success_in_between_restarts_the_clock() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        h.failure_at("x", t0);
        h.failure_at("x", t0 + secs(800));
        assert_eq!(h.success_at(t0 + secs(850)), None);
        // 14 minutes of new failures: 29 minutes since the first one, but
        // the run was broken, so still quiet.
        h.failure_at("x", t0 + secs(900));
        assert_eq!(h.failure_at("x", t0 + secs(1740)), None);
        assert!(h.failure_at("x", t0 + secs(1801)).is_some());
    }

    #[test]
    fn a_restored_outage_recovers_with_the_full_duration_and_never_realerts() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        // The previous process pushed Down 40 minutes ago, then was restarted.
        h.restore(t0 - secs(2400), 19, "unknown issuer");
        assert!(h.is_failing());
        // Still broken after the restart: no second Down, however long.
        assert_eq!(h.failure_at("still", t0), None);
        assert_eq!(h.failure_at("still", t0 + secs(3600)), None);
        // Fixed: one Recovered, measured from the original first failure.
        assert_eq!(
            h.success_at(t0 + secs(3660)),
            Some(Transition::Recovered {
                down_for: secs(6060),
                failures: 21,
            })
        );
        assert!(!h.is_failing());
    }

    #[test]
    fn restore_after_an_early_success_still_sends_the_back_push() {
        // Startup calls can succeed before the marker is read (the fix was
        // applied before the restart): the next success must still push.
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        assert_eq!(h.success_at(t0), None);
        h.restore(t0 - secs(1800), 5, "tls");
        assert_eq!(
            h.success_at(t0 + secs(60)),
            Some(Transition::Recovered {
                down_for: secs(1860),
                failures: 5,
            })
        );
    }

    #[test]
    fn restore_keeps_the_earlier_of_the_two_first_failures() {
        let h = EdgeHealth::new(secs(900));
        let t0 = Instant::now();
        h.failure_at("x", t0 - secs(100));
        h.restore(t0 - secs(50), 1, "tls");
        assert_eq!(
            h.success_at(t0),
            Some(Transition::Recovered {
                down_for: secs(100),
                failures: 2,
            })
        );
    }

    #[test]
    fn marker_round_trips_through_the_file() {
        let dir = std::env::temp_dir().join(format!("edge-health-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("edge-health.json");
        assert_eq!(read_marker(&path), None);
        let m = Marker {
            down_since_unix: 1_765_225_633,
            alerted_unix: 1_765_226_534,
            failures: 19,
            last_error: "error sending request".to_string(),
        };
        write_marker(&path, &m).unwrap();
        assert_eq!(read_marker(&path), Some(m));
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_past_unix_time_maps_to_an_earlier_instant() {
        let now = Instant::now();
        let then = instant_at_unix(unix_now() - 600, now);
        let d = now.duration_since(then);
        assert!(d >= secs(599) && d <= secs(601), "{:?}", d);
        // The future (clock went backwards) clamps to now.
        assert_eq!(instant_at_unix(unix_now() + 600, now), now);
    }

    #[test]
    fn only_auth_and_server_errors_count_as_the_edge_failing() {
        for s in [401, 403, 500, 502, 503] {
            assert!(status_is_edge_failure(s), "{}", s);
        }
        for s in [200, 201, 400, 404, 409, 422] {
            assert!(!status_is_edge_failure(s), "{}", s);
        }
    }

    #[test]
    fn push_text_has_the_error_and_the_certificate_hint() {
        let (title, body) = message(&Transition::Down {
            down_for: secs(3900),
            failures: 7,
            last_error: "invalid peer certificate: UnknownIssuer".to_string(),
        });
        assert_eq!(title, "Netgate edge not answering");
        assert!(body.contains("1 h 5 min"));
        assert!(body.contains("7 failures"));
        assert!(body.contains("UnknownIssuer"));
        assert!(body.contains("/etc/nordkraft/pfsense.pem"));
        let (title, body) = message(&Transition::Recovered {
            down_for: secs(1200),
            failures: 3,
        });
        assert_eq!(title, "Netgate edge back");
        assert!(body.contains("20 min"));
    }
}
