# Public TCP ports (`nordkraft expose`): operator notes

`nordkraft expose` makes one port of one container reachable from the internet for
protocols that are not HTTP(S). It runs on the controller and programs the same pfSense +
HAProxy the HTTPS ingress uses (see [INGRESS_PFSENSE.md](INGRESS_PFSENSE.md)). Tenant-facing
guide: `docs/guides/expose.md`. Design and reasoning: Project doc
`claude/public-ports-design.md`.

> **Status (v0.3.62).** The API, CLI, MCP tools, database model, lifecycle and reconciler
> are tested (unit tests, a database-backed reconciler test, and the whole flow against a
> stateful fake of the pfSense REST API whose field names follow the package source,
> `pfrest/pfSense-pkg-RESTAPI`). **The §5 checklist was run on the Netgate on 2026-12-05**
> (pfSense Plus 24.11, REST API package 2.7.7, HAProxy 2.9.11): every step passed, including
> connections from an allowed and from a not-allowed address, a 10-minute idle `psql`
> session, and SNI routing. The one thing not seen is the dropped connection in the
> firewall log (the pass rules do not log and the default-block log showed no entry); the
> drop itself was observed as a timeout. Two findings from that run are in §2 and §5.1.

---

## 1. What it creates on the firewall

Everything carries the name `nk_exp_<id>`, where `<id>` is the row id in the `exposures`
table. Nothing is found by a stored pfSense id.

**Port mode** (one public port per exposure, any TCP):

| Object | Name | What |
|---|---|---|
| Firewall alias (network) | `nk_exp_<id>` | the source allowlist. Absent for `--public` |
| HAProxy backend | `nk_exp_<id>` | one server: the container address and port, no health check |
| HAProxy frontend | `nk_exp_<id>` | type `tcp`, listens on the public address (`custom`), that port, connection limits |
| WAN rule | description starts with `nk_exp_<id> ` | pass IPv4 TCP from the alias (or `any`) to the public address, that port |
| Static route | `<container>/32` via the node | shared with HTTPS ingress |

**SNI mode** (TLS passthrough, one shared port, routed by hostname):

| Object | Name | What |
|---|---|---|
| HAProxy frontend | `nk_sni` | created on first use and kept afterwards, even with no exposure left (it then closes every connection): type `https` (TCP mode with ClientHello inspection), no default backend |
| WAN rule | description starts with `nk_sni ` | pass IPv4 TCP from `any` to the SNI port |
| HAProxy backend | `nk_exp_<id>` | as above |
| ACL on `nk_sni` | `nk_exp_<id>_sni` | `ssl_sni_matches <hostname>` |
| ACL on `nk_sni` | `nk_exp_<id>_src` | `source_ip <cidr> <cidr> …`. Absent for `--public` |
| Action on `nk_sni` | | `use_backend nk_exp_<id> if nk_exp_<id>_sni nk_exp_<id>_src` |

In port mode the allowlist lives in pf: a packet from anyone else never reaches HAProxy, and
changing the list rewrites the alias without reloading HAProxy. In SNI mode the port is open
in pf and the allowlist is the source ACL; a connection whose hostname or source matches
nothing is closed.

Do not rename or edit these objects by hand. The reconciler recreates what is missing and
removes `nk_exp_<n>` objects that have no row.

---

## 2. Configuration

Enabled when `INGRESS_ENABLED=true` and `PFSENSE_API_URL` / `PFSENSE_API_KEY` are set (the
same switches as ingress). In `--dev` the edge is simulated: the API behaves the same and
nothing is opened.

| Variable | Default | Meaning |
|---|---|---|
| `EXPOSE_ENABLED` | `true` | set `false` to switch the feature off |
| `EXPOSE_DOMAIN` | `tcp.<INGRESS_BASE_DOMAIN>` | public name of port-mode exposures; parent of SNI names |
| `EXPOSE_PORT_MIN` / `EXPOSE_PORT_MAX` | `10000` / `10999` | port-mode range |
| `EXPOSE_SNI_PORT` | `8443` | the one shared SNI port |
| `EXPOSE_LISTEN_ADDRESS` | `INGRESS_PUBLIC_IP` | HAProxy listen address. A literal address is sent as `custom` (works on every REST API version); an interface reference such as `wan_ipv4` needs REST API ≥ 2.11 |
| `EXPOSE_ALLOW_PUBLIC` | `true` | may tenants use `--public` |
| `EXPOSE_MAX_CONNECTIONS` | `200` | concurrent connections per port-mode exposure |
| `EXPOSE_SNI_MAX_CONNECTIONS` | `2000` | concurrent connections on the shared SNI frontend |
| `EXPOSE_SRC_MAX_CONN` | `50` | concurrent connections from one source address |
| `EXPOSE_SRC_CONN_RATE` | `100` | new connections per 10 s from one source address |
| `EXPOSE_SRC_LIMITS` | `true` | `false` leaves the per-source limits out |
| `EXPOSE_IDLE_TIMEOUT_MS` | `3600000` | idle timeout, both directions (database sessions) |
| `EXPOSE_RECONCILE_INTERVAL` | `60` | seconds between reconciler passes |
| `EXPOSE_VERIFY_INTERVAL` | `600` | seconds between full edge inventories |
| `PFSENSE_CA_CERT` | unset | PEM file to verify the pfSense API certificate against |
| `PFSENSE_VERIFY_SSL` | `false` | verify against system roots |

The quota is `plans.max_public_ports` (default 5), per account:

```sql
UPDATE plans SET max_public_ports = 10 WHERE id = '<plan>';
```

**The pfSense API certificate.** The API key can rewrite the firewall. Until v0.3.62 the
HAProxy client accepted any certificate. The controller now verifies it: the Netgate's
webgui certificate is the self-signed GUI default (`CN=pfSense-69465310c6be3`, SAN
`DNS:pfSense-69465310c6be3`, no IP address, expires 2027-01-22), so it cannot be verified
when the API is addressed as `https://10.0.0.1:8443`. Since 2026-12-05 the controller
(rasp2) therefore has `10.0.0.1 pfSense-69465310c6be3` in `/etc/hosts`, the certificate in
`/etc/nordkraft/pfsense.pem`, and in `/etc/nordkraft/controller.env`:

```
PFSENSE_API_URL=https://pfSense-69465310c6be3:8443
PFSENSE_CA_CERT=/etc/nordkraft/pfsense.pem
```

(`EnvironmentFile` wins over the unit's `Environment=PFSENSE_API_URL`.) When the GUI
certificate is renewed or replaced, export the new one to `pfsense.pem` and, if its name
changed, update the hosts entry and the URL; until then every pfSense call fails loudly.
A certificate with `IP:10.0.0.1` in its SAN would make the hosts entry unnecessary.

Since v0.3.66 the controller also tells the owner (the `NOTIFY_TO` address of the signup backend): when pfSense/HAProxy calls have failed
without a single success for more than 15 minutes it sends one ntfy push (through the signup
backend's `/api/internal/notify`, the same path account deletion uses) with the last error
and the hint above, and one more when calls succeed again. While calls fail it probes
`/api/v2/system/restapi/version` once a minute; otherwise it never calls the edge on its
own. Journal lines carry the prefix `Edge health:` (`services/edge_health.rs`).

The usual fix (new `pfsense.pem`, restart) would lose the "back" push, since the tracker is
in memory. So the Down push also writes a marker, `edge-health.json` in the unit's working
directory (`/opt/garage-cloud` on the controller), or in `$STATE_DIRECTORY`, or at
`EDGE_HEALTH_STATE=/path.json`; `EDGE_HEALTH_STATE=` (empty) turns it off. The marker is
read at the next start and removed when the first successful call sends "Netgate edge
back", with the real outage duration. Delete it by hand only if you never want that push.

---

## 3. DNS

Nothing to create if `*.<base domain>` already points at the public address: a DNS wildcard
also covers `tcp.<base>` and `<name>.tcp.<base>`. Do not create an explicit record for
`tcp.<base>` without also creating `*.tcp.<base>`: an explicit name stops the wildcard from
covering what is below it.

`tcp` is now a reserved ingress subdomain.

---

## 4. Lifecycle

| Event | What happens |
|---|---|
| `expose add` | row first (reserves port / hostname), then the edge. If the edge fails, everything is removed again |
| `expose allow` | row first, then the edge. A failed edge step marks the row `error`; the reconciler applies it |
| container stopped / failed | within one reconciler pass the edge objects are removed; the row stays `disabled` |
| container started | the edge objects are created again, same address |
| container address changed | the backend is re-pointed |
| `nordkraft rm` | ports are closed before the container is removed, rows deleted after |
| `--ttl` passed | closed and deleted |
| tenant purge / account deletion | closed and deleted before containers go |
| pfSense config restored | the next inventory (≤ `EXPOSE_VERIFY_INTERVAL`) recreates what is missing |
| edge object without a row | removed at the next inventory |

A port that cannot be closed keeps its row in status `removing` and is retried every pass,
so it stays visible in `nordkraft expose ls`.

Audit: every open, change and close is written to `deploy_events` with phase `expose`
(`nordkraft events`), and logged on the controller with the user id and VPN address.

Operator kill switch, until there is an admin endpoint:

```sql
-- close one exposure at the next pass (≤ 60 s)
UPDATE exposures SET status = 'removing' WHERE id = <id>;
-- close everything a tenant has open
UPDATE exposures SET status = 'removing' WHERE user_id = '<user id>';
```

---

## 5. First run on the Netgate: checklist

Run these once, in order. Each line is one thing that could not be tested without the
firewall.

1. **REST API version and address formats.** `GET /api/v2/system/restapi/version`.
   - **≥ 2.7** is needed for SNI mode: the `ssl_sni_matches` and `source_ip` ACL
     expressions are missing from 2.6.x (`HAProxyFrontendACL` only has `host_*`/`path_*`).
     Port mode works on 2.6.x. 2.7.7 is the last release that installs on pfSense Plus
     24.11; 2.8+ wants Plus 25.11.1.
   - The HAProxy listen address is the public address as `custom` (default). `wan_ipv4`
     style interface references are refused by `HAProxyFrontendAddress` before 2.11.
   - The rule interface is sent as `wan` and must match the REST API's interface
     representation setting (`represent_interfaces_as`, here `id`). Set
     `PFSENSE_WAN_INTERFACE` if yours differs; the IPv6 rules use the same value.
2. **Port mode.** `nordkraft expose add <c> --port <p> --allow <your address>`. In pfSense
   check: alias `nk_exp_<id>`, frontend and backend `nk_exp_<id>`, WAN rule with the alias
   as source. Connect from the allowed address; connect from another address and see it
   dropped in the firewall log.
3. **HAProxy accepts the config.** Services → HAProxy shows no config error after step 2.
   The connection-limit lines are checked against HAProxy 2.8 in the test suite; pfSense
   ships a newer build.
4. **Idle session.** Leave a `psql` session idle for 10 minutes; it must survive.
5. **Allowlist change.** `nordkraft expose allow <c> --add <second address>` while the
   session from step 4 is open: the session stays up, the second address can connect.
6. **`--public` and back.** `expose allow <c> --public -y`, then `--set <address>`: the rule
   source goes `any` → alias, and the alias is gone in between.
7. **SNI mode.** `nordkraft expose add <tls container> --port <p> --sni --allow <addr>`.
   Frontend `nk_sni` exists with two ACLs and one action. `openssl s_client -connect
   <name>.tcp.<base>:8443 -servername <name>.tcp.<base>` reaches the container; a wrong
   `-servername` is closed.
8. **Close.** `nordkraft expose rm <c>`: nothing named `nk_exp_<id>` is left, the HTTPS
   ingress still works.
9. **Remove the container** with a port open: the port is gone afterwards.
10. **IPv6.** `nordkraft ipv6 open <c> --allow <v6>`: one rule per port with that source.
    `nordkraft ipv6 close <c>` removes exactly those rules.

If a step fails, the controller log has the pfSense API's own message
(`journalctl -u <controller unit> | grep -E "nk_exp_|pfSense API"`).

---

## 6. Known limits

- TCP only. UDP needs a DNAT backend behind the same `PublicPortBackend` trait.
- The container sees the firewall's address, not the client's.
- A reload of HAProxy (any ingress or expose change except a port-mode allowlist change)
  leaves existing connections on the old process until they end.
- Own hostnames in SNI mode are verified when they are added, not afterwards.
- `--public` has no payment-method gate yet; it is available to every active account while
  `EXPOSE_ALLOW_PUBLIC=true`.
- One uplink: a flood against a `--public` port affects every tenant.
