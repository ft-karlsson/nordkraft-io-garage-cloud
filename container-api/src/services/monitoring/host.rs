//! The node's own numbers and the per-container counters that live in
//! procfs and the cgroup tree rather than in containerd.
//!
//! Everything here is a file read and a parse. The parsers are pure and
//! unit-tested; the readers return `None` when a file is missing or odd,
//! because a metric nobody could read is a NULL, never a zero.

use std::fs;
use std::path::{Path, PathBuf};

/// `/proc/loadavg`: 1, 5 and 15 minute load averages.
pub fn parse_loadavg(s: &str) -> Option<(f64, f64, f64)> {
    let mut it = s.split_whitespace();
    let a = it.next()?.parse().ok()?;
    let b = it.next()?.parse().ok()?;
    let c = it.next()?.parse().ok()?;
    Some((a, b, c))
}

/// `/proc/meminfo`: (MemTotal, MemAvailable) in MB.
pub fn parse_meminfo(s: &str) -> Option<(u64, u64)> {
    let mut total = None;
    let mut avail = None;
    for line in s.lines() {
        let mut parts = line.split_whitespace();
        match parts.next() {
            Some("MemTotal:") => total = parts.next().and_then(|v| v.parse::<u64>().ok()),
            Some("MemAvailable:") => avail = parts.next().and_then(|v| v.parse::<u64>().ok()),
            _ => {}
        }
        if total.is_some() && avail.is_some() {
            break;
        }
    }
    Some((total? / 1024, avail? / 1024))
}

/// `/proc/net/dev` (any namespace's): (rx_bytes, tx_bytes) of one interface.
pub fn parse_net_dev(s: &str, iface: &str) -> Option<(u64, u64)> {
    for line in s.lines() {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != iface {
            continue;
        }
        let f: Vec<&str> = rest.split_whitespace().collect();
        // rx: bytes packets errs drop fifo frame compressed multicast (8)
        // tx: bytes packets errs drop fifo colls carrier compressed (8)
        if f.len() < 9 {
            return None;
        }
        return Some((f[0].parse().ok()?, f[8].parse().ok()?));
    }
    None
}

/// cgroup v2 `cpu.stat`: `usage_usec`.
pub fn parse_cpu_stat(s: &str) -> Option<u64> {
    s.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == "usage_usec").then(|| v.trim().parse().ok()).flatten()
    })
}

/// `/proc/<pid>/cgroup` on a cgroup v2 host: the one `0::<path>` line.
pub fn parse_cgroup_v2_path(s: &str) -> Option<String> {
    s.lines().find_map(|l| {
        let rest = l.strip_prefix("0::")?;
        let p = rest.trim();
        (!p.is_empty()).then(|| p.to_string())
    })
}

// ---------------------------------------------------------------------------
// Readers
// ---------------------------------------------------------------------------

pub fn loadavg() -> Option<(f64, f64, f64)> {
    parse_loadavg(&fs::read_to_string("/proc/loadavg").ok()?)
}

pub fn meminfo_mb() -> Option<(u64, u64)> {
    parse_meminfo(&fs::read_to_string("/proc/meminfo").ok()?)
}

/// Byte counters of `iface` in the host's own network namespace.
pub fn uplink_bytes(iface: &str) -> Option<(u64, u64)> {
    if iface.trim().is_empty() {
        return None;
    }
    parse_net_dev(&fs::read_to_string("/proc/net/dev").ok()?, iface)
}

/// Byte counters of `iface` inside the network namespace of `pid`. For a
/// Kata container the task pid is the VMM, whose namespace holds the
/// container's macvlan `eth0`; the kernel exposes that namespace's counters
/// as the process's own `/proc/<pid>/net/dev`, so no nsenter is needed.
pub fn netns_bytes(pid: u32, iface: &str) -> Option<(u64, u64)> {
    let p = PathBuf::from(format!("/proc/{pid}/net/dev"));
    parse_net_dev(&fs::read_to_string(p).ok()?, iface)
}

/// The sandbox cgroup of `pid` on the host: (memory.current, cpu usage_usec).
/// For Kata that cgroup holds the VMM and the guest's whole RAM; it is what
/// the node spends on the container, as opposed to what runs inside it.
pub fn host_cgroup(pid: u32) -> (Option<u64>, Option<u64>) {
    let Some(rel) = fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|s| parse_cgroup_v2_path(&s))
    else {
        return (None, None);
    };
    let dir = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    let mem = fs::read_to_string(dir.join("memory.current"))
        .ok()
        .and_then(|s| s.trim().parse().ok());
    let cpu = fs::read_to_string(dir.join("cpu.stat"))
        .ok()
        .and_then(|s| parse_cpu_stat(&s));
    (mem, cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loadavg_parses() {
        assert_eq!(
            parse_loadavg("0.11 0.17 0.24 1/612 191457\n"),
            Some((0.11, 0.17, 0.24))
        );
        assert_eq!(parse_loadavg("garbage"), None);
    }

    #[test]
    fn meminfo_parses_to_mb() {
        let s = "MemTotal:       32768000 kB\nMemFree:         1000 kB\nMemAvailable:   16384000 kB\nBuffers: 1 kB\n";
        assert_eq!(parse_meminfo(s), Some((32000, 16000)));
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn net_dev_picks_the_interface() {
        let s = "Inter-|   Receive                                                |  Transmit\n\
                 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n\
                    lo:       0       0    0    0    0     0          0         0        0       0    0    0    0     0       0          0\n\
                  eth0: 195006079  259406    0    0    0     0          0    150529 11061246  117450    0    0    0     0       0          0\n\
             tap0_kata: 11054458  117354    0    0    0     0          0         0 195011537  259502    0    0    0     0       0          0\n";
        assert_eq!(parse_net_dev(s, "eth0"), Some((195006079, 11061246)));
        assert_eq!(parse_net_dev(s, "tap0_kata"), Some((11054458, 195011537)));
        assert_eq!(parse_net_dev(s, "eth1"), None);
    }

    #[test]
    fn cpu_stat_and_cgroup_path_parse() {
        assert_eq!(
            parse_cpu_stat("usage_usec 5297246299\nuser_usec 4070620851\nsystem_usec 1226625448\n"),
            Some(5297246299)
        );
        assert_eq!(parse_cpu_stat("user_usec 1\n"), None);
        assert_eq!(
            parse_cgroup_v2_path("0::/system.slice:nerdctl:3bfe04ac\n"),
            Some("/system.slice:nerdctl:3bfe04ac".to_string())
        );
        assert_eq!(parse_cgroup_v2_path("12:memory:/foo\n"), None);
    }
}
