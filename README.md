# Nordkraft Cloud

**Secure containers and sandboxes on hardware you control. One binary, one CLI, private by default.**

> **Mark II.** The platform runs in production at [cloud.nordkraft.io](https://cloud.nordkraft.io) with early-access users. Signup is by invitation; the stack in this repository is what runs there.

This repository is the whole stack: the controller and agent (`container-api`), the CLI (`client-cli`), the in-sandbox daemon, the energy meter and the user documentation. It is open source so that you can read how it works, run it on your own machines, and leave whenever you want.

The same stack is offered two ways:

| | **Garage Cloud** | **Nordkraft Cloud** |
|---|---|---|
| For | Side projects, experiments, students, home-labbers | Small teams, professional developers, companies |
| What | Early access on refurbished Dell servers in a rack in a garage in Ry, Denmark. 0 kr/month for now. | A managed, sovereign cloud: fully hosted in Denmark on hardware I own, or the same stack installed and run on your own infrastructure |
| Where | [garagecloud.dk](https://garagecloud.dk) | [cloud.nordkraft.io](https://cloud.nordkraft.io) |

The vision behind both is at [nordkraft.io](https://nordkraft.io). The manual is at [docs.nordkraft.io](https://docs.nordkraft.io) (Danish).

---

## What problem does this solve?

You have something that deserves proper infrastructure without the overhead: a side project, an internal app, a database, or an AI agent that needs a safe place to run commands. Most container tooling assumes you are either all-in on Kubernetes or fine with `docker compose up` on one machine. Most sandbox products assume you are fine with an API key and someone else's data centre.

Nordkraft sits in between. Your containers get real IP addresses, WireGuard makes them reachable from anywhere, and the CLI keeps it simple. Nothing is public until you say so. No YAML sprawl, no reverse-proxy maze, no dashboard to babysit.

---

## Seven things it does well

1. **Isolated containers.** Every container runs in its own [Kata Containers](https://katacontainers.io) micro-VM with its own kernel, not just a namespace. One host, several tenants, real separation.
2. **Private by default, published with one command.** Your WireGuard tunnel is your identity, so there are no passwords or API keys. When you are ready: `nordkraft ingress enable` for HTTPS on a subdomain, `nordkraft domain add` for your own domain with automatic TLS, or `nordkraft expose` for one TCP port (a database, a broker, your own TLS) opened only to the addresses you allow.
3. **Sandboxes for agents.** `nordkraft shell`, `nordkraft exec` and a lifecycle in the container spec (`auto_stop`, `auto_delete`, labels, `wait`). A daemon inside the micro-VM owns the wire, so stdin, stdout, exit codes and files behave. A [Mastra sandbox provider](examples/mastra-nordkraft) shows an agent running every command on your own hardware. Isolation is in place; the paper trail (a log of what the agent ran) is the next step.
4. **An MCP server built in.** `nordkraft mcp install` gives Claude Code, Claude Desktop or Cursor the same tools the CLI has, through your own tunnel. The agent can do exactly what you can, only while your tunnel is up.
5. **Monitoring you can see.** Every node reports once a minute what each container uses and what state it is in. The controller keeps minutes for a week and hours forever, and pushes one message when a node goes silent, a container crash-loops or a disk fills, and one when it is fine again. `nordkraft nodes --mine` shows the actual machine your containers run on.
6. **Yours, and yours to take with you.** Declarative `.nk` specs with `diff` and `upgrade`, a private image registry (`nordkraft push`), `backup` and `restore` of any volume as a single file, enforced volume quotas, extra WireGuard peers for teammates or CI. All of it AGPL, all of it self-hostable.
7. **Watts and CO₂ per container.** Every node is metered at the wall. `nordkraft energy` shows each container's share of what the machine actually drew, and its CO₂ from Energinet's live grid intensity.

---

## Quick start

> **Self-hosting:** `sudo bash scripts/install-node.sh --dev` gives you a local API in minutes (no WireGuard, bridge networking); `--mode hybrid|controller|agent` for production nodes. See [`setup/SELF_HOSTING.md`](setup/SELF_HOSTING.md).

```bash
# Install the CLI with the invite token from your activation mail
curl -fsSL https://cloud.nordkraft.io/install.sh | sh -s NKINVITE-your-token

# Deploy your first container
nordkraft deploy nginx:alpine --name my-app -p 80

# See it running: direct container IP over WireGuard, no proxy
nordkraft list

# Publish it when you are ready
nordkraft ingress enable my-app --subdomain my-app
# → https://my-app.nordkraft.cloud

# Let an agent use it
nordkraft mcp install
```

---

## How it works

```
Your laptop  →  WireGuard  →  Controller  →  NATS  →  Agent nodes  →  Kata micro-VMs
```

Your WireGuard connection *is* your authentication. When you connect, the controller resolves your source IP to your public key to your account. Every container operation flows through that tunnel; the API has no public surface.

Containers run with VM-level isolation via Kata Containers on top of containerd. Each container gets its own network and its own IP address.

```
┌──────────────────────┐          ┌──────────────────────┐
│  HOST A: Controller  │          │  HOST B: Agent node  │
│                      │   NATS   │                      │
│  • WireGuard         │◄────────►│  • Kata Containers   │
│  • Container API     │          │  • Your workloads    │
│  • PostgreSQL        │          │  • 172.21.x.x IPs    │
│  • NATS server       │          └──────────────────────┘
│                      │
│  In hybrid mode:     │          ┌──────────────────────┐
│  • Kata Containers   │   NATS   │  HOST C: Agent node  │
│  • Local workloads   │◄────────►│  • Kata Containers   │
│                      │          │  • More workloads    │
└──────────────────────┘          └──────────────────────┘
         ▲
         │ WireGuard (encrypted)
         │
    Your laptop / CI / an agent
```

Add agent nodes to add capacity. The controller discovers them over NATS and places new containers by the disk each node actually has free.

### Minimum hardware

- Any machine running Ubuntu 22.04 or 24.04, x86_64 or aarch64. A Raspberry Pi 4 is enough for a controller.
- Old laptops, mini PCs, refurbished office hardware all work as agent nodes.

---

## Repository layout

| Path | What |
|---|---|
| [`container-api/`](container-api) | The server: controller, agent and hybrid mode in one binary (`nordkraft-node`) |
| [`client-cli/`](client-cli) | The `nordkraft` CLI, including the MCP server |
| [`nordkraft-meterd/`](nordkraft-meterd) | Reads the power meters and publishes watts per node |
| [`docs/`](docs) | The user manual at docs.nordkraft.io (Danish, MkDocs) |
| [`setup/`](setup) | Operator documentation: self-hosting, WireGuard, ingress, custom domains, expose, energy, monitoring, quotas, account lifecycle |
| [`scripts/`](scripts) | Install and uninstall scripts for the CLI and for nodes |
| [`examples/`](examples) | Integrations, including the Mastra sandbox provider |

---

## Technology

- **[Rust](https://rust-lang.org)** for the API, the CLI and the in-sandbox daemon
- **[WireGuard](https://wireguard.com)** for the tunnel and the identity
- **[Kata Containers](https://katacontainers.io)** on containerd for VM-level isolation
- **[NATS](https://nats.io)** for controller-to-agent messaging
- **[PostgreSQL](https://postgresql.org)** for state, telemetry and energy on the controller
- **pfSense** on a Netgate for HTTPS ingress, custom domains and exposed ports (see [`setup/INGRESS_PFSENSE.md`](setup/INGRESS_PFSENSE.md))

---

## Development

```bash
git clone https://github.com/ft-karlsson/nordkraft-io-garage-cloud
cd nordkraft-io-garage-cloud

# The quickest loop: a dev node on a Linux machine or VM
sudo bash scripts/install-node.sh --dev

# Or run the server directly
docker run -p 4222:4222 nats:latest
export DEV_MODE=true NATS_URL=nats://127.0.0.1:4222 NORDKRAFT_MODE=hybrid NODE_ID=dev-node
cargo run --manifest-path container-api/Cargo.toml
```

`DEV_MODE=true` bypasses WireGuard auth so you can develop without a tunnel. `scripts/smoke-dev.sh` runs the end-to-end smoke test against a dev node.

---

## Security

Your WireGuard key is your credential, enforced at the kernel level. No passwords in config files, no API tokens to rotate.

- **Identity:** WireGuard public-key authentication
- **Isolation:** Kata Containers, each container with its own kernel and memory
- **Network:** per-tenant nftables rules and macvlan; containers are private until you publish them, and an exposed port is open only to the addresses you allow
- **Storage:** XFS project quotas per volume; encrypted disks on the hosted nodes
- **API:** reachable only through the tunnel; all queries parameterized (sqlx)
- **Monitoring:** the controller watches nodes, containers and the edge firewall and tells the owner of the installation when something is wrong

Self-hosting is at your own risk. Read [`setup/SELF_HOSTING.md`](setup/SELF_HOSTING.md) and take the measures your situation needs.

---

## Open source

The core is licensed under [AGPL-3.0](https://www.gnu.org/licenses/agpl-3.0.html). You can use, modify and self-host it freely. If you offer it as a network service, your changes must be open sourced under the same license.

The infrastructure configuration of the hosted platform is not public.

**Found a bug?** Open an issue or a PR.
**Have a question?** frederik@nordkraft.io

---

*Built in Ry, Denmark, on hardware that would otherwise have been scrapped.*
