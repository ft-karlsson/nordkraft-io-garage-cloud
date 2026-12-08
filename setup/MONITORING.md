# Monitoring Foundation: what every node and container is doing, and who gets told

Every agent reports, once a minute, what each of its containers used and
what state it is in. The controller keeps the minute rows for a week, rolls
them up hourly for good, and is the one place that decides when something
is wrong. When it is, the owner of the installation gets one push through
ntfy, and one more when it is fine again. Nothing polls, nothing scrapes,
and no second database appears: the pipeline is the energy pipeline
(`setup/ENERGY.md`) with more columns.

What this is for, in order:

1. **Noticing.** A node that stops sending heartbeats, a container that
   restarts in a loop or dies while it should run, a disk filling up.
2. **Metering.** The hourly rows carry running minutes per container and the
   allocation it had, which is what an invoice reads. Measured CPU and
   memory are for operations and transparency, never for the bill.
3. **Abuse signals, later.** Bytes out and CPU pinned for days come from
   here. Connections per second and destinations do not: see "Not here".

## Pieces

| piece | runs where | does |
| --- | --- | --- |
| agent (`container-api`, every node that runs containers) | the node | every 30 s: scans containerd for container states and keeps a snapshot the heartbeat carries; every 60 s: reads task metrics and `/proc/<pid>/net/dev` per container, publishes one `nordkraft.telemetry.node` message |
| controller (`container-api`) | the controller | subscribes, writes minute rows, diffs state snapshots into `container_state_changes`, rolls up hourly, prunes, evaluates alarms, pushes to ntfy |
| Postgres `garage_cloud` | the controller host | six tables (below); the same database as everything else |
| signup backend `/api/internal/notify` | the controller host | relays alarm pushes to ntfy, as account deletion and edge health already do |
| a cron on another host | rasp1 or any WireGuard peer | curls `GET /api/health` on the controller once a minute and pushes to ntfy itself when it fails: the controller cannot report its own death |

## Wire formats

### `nordkraft.telemetry.node`: one message per node per minute

Plain JSON. Counters are cumulative where the kernel keeps them cumulative;
the controller stores deltas.

```json
{
  "node_id": "ry-optiplex-1",
  "ts": "2026-12-08T21:00:00Z",
  "interval_s": 60.0,
  "containers": [
    {
      "container_id": "3bfe04acd343…",
      "name": "app-9c6b79c6-…",
      "state": "running",
      "cpu_usec": 1234567,
      "mem_bytes": 258486272,
      "mem_limit_bytes": 536870912,
      "pids": 19,
      "rx_bytes": 2415,
      "tx_bytes": 2680,
      "host_mem_bytes": 1319198720,
      "host_cpu_usec": 2345678
    }
  ]
}
```

| field | source | meaning |
| --- | --- | --- |
| `cpu_usec` | containerd `Tasks.Metrics`, guest cgroup | CPU time used in the interval, microseconds |
| `mem_bytes`, `mem_limit_bytes` | same | the customer's process memory, and the limit it runs under |
| `pids` | same | processes in the container |
| `rx_bytes`, `tx_bytes` | `/proc/<task pid>/net/dev`, interface `eth0` | bytes in and out of the container's macvlan interface over the interval |
| `host_mem_bytes`, `host_cpu_usec` | host cgroup `system.slice/nerdctl:<id>` | the whole sandbox: guest kernel, VMM, virtiofsd. What the node actually spends |

A container with no live task (stopped, exited) appears with its `state`
and nulls for the counters; the row still says it existed that minute.

### Heartbeat: `NodeMetrics` grows, every 30 s

The existing `nordkraft.nodes.heartbeat` message keeps its fields and
gains, all `serde(default)` so old agents and new controllers (and the
reverse) keep understanding each other:

| field | source | why |
| --- | --- | --- |
| `load_1`, `load_5`, `load_15` | `/proc/loadavg` | absolute, not a percent of something |
| `mem_total_mb`, `mem_available_mb` | `/proc/meminfo` | same reason |
| `uplink_rx_bytes`, `uplink_tx_bytes` | `/proc/net/dev`, `AGENT_INTERFACE` | a saturated NIC when every container looks fine |
| `agent_version` | `CARGO_PKG_VERSION` | a forgotten upgrade shows up |
| `containerd_ok` | the last state scan succeeded | a half-dead node shows up |
| `containers` | containerd `Containers.List` + `Tasks.List` | the state snapshot: per container `container_id`, `name`, `state`, `pid`, `exit_code`, `restarts`, `auto_managed` |

`state` is what containerd says: `running`, `stopped` (a container with no
task, or a task in STOPPED), `created`, `paused`. `restarts` is the number
of times the agent has seen the task pid change since the agent started;
containerd's restart plugin brings a crashed Kata task back with a new pid,
so a crash loop is a counter that climbs. `auto_managed` is true when the
container carries a `nordkraft.auto_stop` or `nordkraft.max_lifetime`
label: the reaper is allowed to stop those, so a stop is not an alarm.

The snapshot is **level-based**, which is the whole point. The controller
does not need to hear the crash; it needs the next heartbeat, which
carries the truth again. A lost message, a NATS restart or a controller
deploy costs nothing. That is why there is no JetStream here, and why the
agent does not try to re-send events.

### Why samples ride a separate message

The heartbeat is the liveness signal; it should stay small and never wait
on metrics. The sample message is bigger and lossy by nature: a missing
minute shows as `samples < 60` in the hour, the same way the energy table
already tolerates a missing reading. The agent keeps the last ten minutes
of samples in a ring buffer and flushes them when NATS is back, which
covers the realistic outage (a NATS or controller restart) for free.

## What is measured, and what the two memory numbers mean

Kata containers are VMs. Two things are therefore true at once about one
container, and both are stored:

| | guest (`mem_bytes`, `cpu_usec`) | host (`host_mem_bytes`, `host_cpu_usec`) |
| --- | --- | --- |
| what it is | the cgroup inside the VM, as containerd's task metrics report it | the sandbox cgroup on the node: VM RAM, guest kernel, VMM, virtiofsd |
| who it is for | the customer, alarms about the customer's process | node capacity, oversubscription, "why is this box full" |
| example, same container, same moment | 258 MB of 512 MB, 3,046 s CPU, 19 pids | 446 MB, 11,088 s CPU, 9 host processes |

Measured on dellopt1 on 2026-12-08, with the agent's own rows checked
against the cgroup files. The sandbox cgroup is
`/sys/fs/cgroup/system.slice:nerdctl:<id>`; the colons in that name are
part of the path, which trips `cut -d:`, so read it whole. Neither number
is on the invoice.

**Network bytes** are read from the container's own network namespace. On
macvlan the container's traffic bypasses the host's netfilter, so there is
no host-side conntrack entry and no host interface that sees it, but the
namespace's `eth0` counters are real and the agent can read them as
`/proc/<task pid>/net/dev` because the task pid is the qemu process. Two
caveats, both documented in the table:

- `rx_bytes` includes LAN broadcast and multicast, because the macvlan is
  in bridge mode. On one idle container 150k of 259k received packets were
  multicast. `tx_bytes` is the clean "bytes out" signal.
- The kernel counters are cumulative and reset when the task restarts. The
  agent differences them like CPU time: a counter that went backwards
  counts its current value as the interval.

## Granularity and retention

| series | sampled | stored | rolled up | kept |
| --- | --- | --- | --- | --- |
| `container_samples_minute` | 60 s on the agent | one row per container per minute | hourly: avg and max of gauges, sum of counters, `running_minutes`, `samples` | 7 days |
| `container_samples_hourly` | | | | forever (this is the metering record) |
| `node_samples_minute` | 30 s heartbeat | the latest heartbeat of each minute | hourly avg and max | 7 days |
| `node_samples_hourly` | | | | forever |
| `container_state_changes` | every heartbeat, diffed | one row per transition | | forever |
| `alarms` | evaluated every minute | one row per open, closed in place | | forever |

Raw counters and bytes, never percentages: a percent loses the limit it was
divided by, and the limit changes on upgrade. Ratios are computed in
queries. The rollup runs on the controller every ten minutes over the last
26 hours, idempotent, exactly as the energy rollup does; a missed run means
the next one does more.

Scale check for 40 nodes at 25 containers each: 1,000 containers, 1.44 M
minute rows a day, 10 M kept, 9 M hourly rows a year, 40 inserts a minute
into Postgres. Narrow rows, routine table. If the daily prune ever gets
slow, partition the minute table by day and drop partitions instead of
deleting. If compression or continuous aggregates are ever wanted,
TimescaleDB is an extension on the same database, so that door stays open
without moving data.

## State, running minutes and what a bill reads

The controller diffs each heartbeat's snapshot against the last state it
stored per container and writes a `container_state_changes` row for every
transition, with the agent's timestamp. Every minute sample also carries
the container's state, and the hourly rollup counts the minutes whose
state was `running` as `running_minutes` per container per hour.

The metering rule this supports, proposed, not yet decided:

- **Compute**, the allocated vCPU and RAM, bills for the minutes the
  container was `running`. Stopped is free.
- **Storage**, the allocated volume GB, bills while the volume exists,
  stopped or not.

Measured CPU and memory never enter it, which is why the sampler does not
have to be trusted for money. A stopped container still holds its IP and
its place in allocation-based placement; the storage fee covers parking,
and the `container_stopped_long` alarm (below) nudges the owner.

## Alarms

One evaluator, on the controller, every minute. An alarm is a row in
`alarms` with `opened_at` and `closed_at`; while open, the same condition
is not reported again. Each transition produces one push through the
owner notify helper (`MailClient::notify`, ntfy via the signup backend),
one line in the journal at warn (open) or info (close). The push carries
node id, container id and the numbers, never a customer's name or address.

Rules are constants in `services/monitoring/alarms.rs` for now. Every rule
we would write today is global; a rules table arrives with the first
per-customer threshold.

| kind | subject | opens when | closes when |
| --- | --- | --- | --- |
| `node_silent` | node | no heartbeat for 5 min from an active node (the controller waits 5 min after its own start before judging) | a heartbeat arrives |
| `node_disk_high` | node | volumes or rootfs filesystem over 90 % used | under 85 % |
| `node_memory_low` | node | `mem_available_mb` under 5 % of total for 5 min | over 10 % |
| `container_crash_loop` | container | 3 or more restarts within 10 min | no restart for 10 min |
| `container_down` | container | state is not `running` for 2 min while `containers.status = 'running'` in the database and the container is not `auto_managed` | running again, or the database says stopped |
| `container_stopped_long` | container | stopped for 30 days | started or removed |
| `container_cpu_pinned` | container | guest CPU above 95 % of its allocation for every hour of the last 48 h | one hour below |

`container_down` leans on the database knowing what the customer wants.
Until this feature nothing recorded a stop: `containers.status` stayed
`running` after `nordkraft stop`. The start and stop routes now record the
intent (`running` or `stopped`) on the row, only flipping rows that are
already in one of those two states, so a deploy in flight or a failed one
keeps its status. The reaper's stops are excluded via `auto_managed`. If
another path turns up that stops a container without telling the
database, this alarm is the thing that will find it.

### Who watches the watcher

The controller cannot alarm about itself. `GET /api/health` answers 200
with `{status, version, nodes_total, nodes_online, open_alarms}` when the
database answers, 503 otherwise. A cron on another WireGuard peer, rasp1
being the obvious one, curls it once a minute and pushes to ntfy on
failure. In-house, no external dead-man service, no new third party in the
privacy text:

```bash
# /etc/cron.d/nordkraft-health on a WireGuard peer that can reach the controller API
* * * * * ftk curl -sf --max-time 10 https://172.20.0.254:8001/api/health >/dev/null \
  || curl -s -d "Controller health check failed on $(hostname) at $(date -u +%FT%TZ)" ntfy.sh/<topic> >/dev/null
```

The topic is the owner's existing one; it lives in the unit file on the
controller host and nowhere in this repository.

## Tables

`setup/migration_monitoring.sql`, idempotent, applied on every controller
start like the other migrations. Customer rows reference `users(id)` with
`ON DELETE CASCADE`, so an account purge takes its monitoring history with
it, the same way the energy tables go.

```text
container_samples_minute   (container_id, ts) PK; user_id, node_id, container_name, state,
                           cpu_usec, mem_bytes, mem_limit_bytes, pids, rx_bytes, tx_bytes,
                           host_mem_bytes, host_cpu_usec, interval_s
container_samples_hourly   (container_id, hour) PK; user_id, node_id, container_name, samples,
                           running_minutes, cpu_usec, cpu_avg_cores, mem_avg_bytes, mem_max_bytes,
                           mem_limit_bytes, pids_max, rx_bytes, tx_bytes, host_mem_avg_bytes,
                           host_cpu_usec, vcpu_alloc, mem_alloc_mb, volume_alloc_mb
node_samples_minute        (node_id, ts) PK; load_1, load_5, load_15, mem_total_mb, mem_available_mb,
                           disk_total_mb, disk_free_mb, rootfs_total_mb, rootfs_free_mb,
                           uplink_rx_bytes, uplink_tx_bytes, containers_running, containers_total,
                           agent_version, containerd_ok
node_samples_hourly        (node_id, hour) PK; samples, load_1_avg, load_1_max, mem_available_min_mb,
                           disk_free_min_mb, rootfs_free_min_mb, uplink_rx_bytes, uplink_tx_bytes,
                           containers_running_avg
container_state_changes    id; container_id, user_id, node_id, container_name, ts, from_state,
                           to_state, exit_code, pid
alarms                     id; kind, subject, node_id, user_id, opened_at, closed_at, details
                           unique (kind, subject) where closed_at is null
```

`container_id` everywhere above is the database's id (`containers.container_id`,
today the same `app-<uuid>` string as the name), never containerd's hex id.
The ingest resolves the agent's id to it by name; a container the database
does not know keeps the agent's id, so it joins nothing and alarms nobody.

`vcpu_alloc`, `mem_alloc_mb` and `volume_alloc_mb` on the hourly row are
copied from `containers` at rollup time, so the metering record carries the
allocation that was in force, not the one that is current.

## Configuration

| variable | default | meaning |
| --- | --- | --- |
| `MONITORING_ENABLED` | `true` | agents sample and snapshot, the controller ingests, rolls up and evaluates |
| `MONITORING_SAMPLE_INTERVAL` | `60` | seconds between telemetry messages (the state scan is always every heartbeat) |
| `MONITORING_ALERTS` | `true` | controller: evaluate alarms and push; `false` still writes the rows |
| `AGENT_INTERFACE` | existing | the uplink whose counters the heartbeat carries |

## Privacy text

The privacy policy on the website has to say this before the feature is
live, in its own words. The substance:

> Pr. container registreres hvert minut: tilstand (kører/stoppet), CPU-tid,
> hukommelse, antal processer og antal bytes ind og ud. Pr. node registreres
> belastning, hukommelse og diskplads. Det er tællere og tilstande, aldrig
> indhold af trafik eller filer. Minutdata slettes efter 7 dage; timedata
> gemmes, fordi de er grundlaget for afregning. Data bruges til drift,
> afregning og til at opdage misbrug, og slettes med kontoen.

## Not here, on purpose

- **Flow metrics** (connections per second, unique destinations and ports).
  macvlan sends container traffic past the host's netfilter, so the agent
  cannot see flows. The Netgate is the gateway and sees everything; that
  work is the "Flow-baserede alarmer" item under Abuse-detektion in Basecamp
  and reads pfSense's state table or a flow export, not the agent.
- **JetStream.** The state snapshot makes lost events harmless and the ring
  buffer covers lost samples. Add it when sub-second reaction or an exact
  audit trail is needed, not before.
- **A customer-facing view.** The tables carry `user_id` from day one, so
  `nordkraft stats` or a status page is a query later, not a migration.
  Customer alarms wait for billing, since that is when a customer has a
  right to them.
- **A rules table.** Constants until the first per-customer threshold.
- **Prometheus, Grafana, a TSDB.** A second component to run, back up,
  secure and name in the privacy text, and a second home for tenant data
  that billing would have to join across. Not at this scale.

## Verifying it

```sql
-- the agent is sampling: one row per container in the last two minutes
SELECT node_id, count(*) FROM container_samples_minute
 WHERE ts > now() - interval '2 minutes' GROUP BY node_id;

-- the heartbeat snapshot is arriving
SELECT node_id, ts, containers_running, containers_total, agent_version
  FROM node_samples_minute ORDER BY ts DESC LIMIT 5;

-- state changes are being diffed (stop and start a container to see two)
SELECT ts, container_name, from_state, to_state FROM container_state_changes
 ORDER BY ts DESC LIMIT 10;

-- open alarms
SELECT kind, subject, node_id, opened_at, details FROM alarms WHERE closed_at IS NULL;

-- what an invoice line would read for one customer last month
SELECT container_name, sum(running_minutes) AS min_running,
       max(vcpu_alloc) AS vcpu, max(mem_alloc_mb) AS mem_mb, max(volume_alloc_mb) AS vol_mb
  FROM container_samples_hourly
 WHERE user_id = $1 AND hour >= date_trunc('month', now() - interval '1 month')
   AND hour <  date_trunc('month', now())
 GROUP BY container_name;
```

To exercise the alarms on a dev node: `nordkraft stop` a container and
flip its row to `status = 'running'` by hand, wait two heartbeats, see the
`container_down` row open; start it, see it close. Stop the agent for six
minutes to see `node_silent` open and close.

## Side finding from the spike

`services/energy/cpu_sampler.rs` says Kata task metrics are the sandbox
cgroup including the VMM. The measurements above show they are the guest
cgroup: the host sandbox had used 11,088 s of CPU where the guest had used
3,046 s, so the VM's own work was more than twice the tenant's. Energy
attribution therefore splits watts by guest CPU time only and leaves that
overhead out of each tenant's share. The monitoring sampler stores both as
`cpu_usec` and `host_cpu_usec`, so the energy code can switch when that is
wanted. Not changed here.
