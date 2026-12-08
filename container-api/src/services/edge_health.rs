// services/edge_health.rs — "is the Netgate still answering?", with a deadline.
//
// Every call the controller makes to the pfSense REST API (firewall rules,
// HAProxy for ingress and custom domains, expose) passes its outcome through
// `watch`. The tracker here remembers when the current run of failures began
// and tells the founder (ntfy, through the signup backend like account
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

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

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
    match NOTIFIER.get() {
        Some(tx) => {
            if tx.send(t).is_err() {
                debug!("Edge health: notifier task gone, push not sent");
            }
        }
        None => debug!("Edge health: no notifier installed (agent or test), push not sent"),
    }
}

/// Title and body of the founder push for one transition. No personal data:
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
        "🧭 Edge health watchdog started (push after {} min of failed pfSense calls)",
        ALERT_AFTER.as_secs() / 60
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
