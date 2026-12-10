# Nordkraft IO

**Secure containers and sandboxes. On hardware you can point at.**

A small, raw and powerful cloud platform: every container in its own micro-VM with its own kernel, private behind your own WireGuard tunnel, published to the world with one command when you say so. Written from scratch in Rust. Open source all the way through.

> **Mark II is out.** The platform runs in production at [cloud.nordkraft.io](https://cloud.nordkraft.io). Early access is by invitation; the stack in this repository is what runs there.

Not Kubernetes. Not Proxmox. Something else: fewer features, chosen with care, that do exactly what hosting workloads needs and not one thing more.

---

## Three names, one stack

| | What it is |
|---|---|
| **Nordkraft IO** | The platform. In daily speech just *Nordkraft*. This repository: controller, agent, CLI, in-sandbox daemon, energy meter and the manual. |
| **Garage Cloud** | The product you can try today. Nordkraft IO in its purest, rawest form: refurbished Dell servers in a rack in the garage in Ry, Denmark, where the platform was created. Early access, 0 kr/month for now. [cloud.nordkraft.io](https://cloud.nordkraft.io) |
| **Nordkraft Cloud** | The company behind it, and what businesses and teams buy when Garage Cloud is not enough: Nordkraft IO as a dedicated cloud, hosted and run in Denmark, or installed on your own infrastructure. |

The thinking behind all of it is at [nordkraft.io](https://nordkraft.io). The manual is at [docs.nordkraft.io](https://docs.nordkraft.io) (Danish).

---

## Seven things it does well

### Isolation that is real
Every container runs in its own [Kata Containers](https://katacontainers.io) micro-VM on KVM, with its own kernel and its own memory. Not a namespace. A machine. You get the security of a real virtual machine with the ease of a container: one deploy, and it runs in a machine of its own. That is why an AI agent can run code here without you having to worry.

### Completely private. Until you want to open something to the world
Your WireGuard key is your identity, so there are no passwords and no API keys. A container is yours alone until you publish it: `nordkraft ingress enable` for HTTPS on a subdomain, `nordkraft domain add` for your own domain with automatic TLS, or `nordkraft expose` for one TCP port (a database, a broker, your own TLS) open only to the addresses you allow. Build in peace; when it is ready, the road to the world is one command, not an evening of DNS and certificates.

### A sandbox for your agent
`nordkraft deploy --sandbox`, then `nordkraft shell` and `nordkraft exec`, with a lifecycle in the container spec: `auto_stop` after idle time, `auto_delete` after that, labels, `wait`. A daemon inside the micro-VM owns the wire, so stdin, stdout, exit codes and files behave. The agent gets a disposable machine in seconds that stops and deletes itself when done and costs nothing meanwhile. Only output goes back to the model. A [Mastra sandbox provider](examples/mastra-nordkraft) is included. Isolation is in place; the paper trail (a log of what the agent ran) is the next step.

### Built for MCP and AI
`nordkraft mcp install` gives Claude Code, Claude Desktop or Cursor the same tools the CLI has, through your own tunnel. No API key to create, lose or rotate. The agent can do exactly what you can, with your rights, and only while your tunnel is up.

### You can see all of it
Every node reports once a minute what each container uses and what state it is in. The controller keeps minutes for a week and hours forever, and sends one message when a node goes silent, a container crash-loops or a disk fills, and one when it is fine again. `nordkraft nodes --mine` shows the actual machine your containers run on.

### Declarative, snapshots and restore built in
Every container is a `.nk` file you can read, `diff` and `upgrade` from. `nordkraft backup` turns any volume into one file on your own machine with no downtime (an LVM snapshot where the node has it), and `nordkraft restore` brings it back with one command: into the same container, onto a new machine, or into your own garage. A private image registry (`nordkraft push`) and enforced volume quotas come with it. Your setup can be recreated from two files, and you can take all of it with you the day you want to.

### Every watt. Every gram.
Every node is metered at the wall. `nordkraft energy` shows each container's share of what the machine actually drew, and its CO₂ from Energinet's live grid intensity for that very minute. An honest number for what your app costs in power and climate, not a yearly average.

---

## Quick start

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

> **Self-hosting:** `sudo bash scripts/install-node.sh --dev` gives you a local API in minutes (no WireGuard, bridge networking); `--mode hybrid|controller|agent` for production nodes. See [`setup/SELF_HOSTING.md`](setup/SELF_HOSTING.md).

---

## Nordkraft IO where you want it

The platform runs on your own infrastructure as well as in the garage. Ubuntu 22.04 or 24.04, AMD or ARM, on bare metal or at Hetzner, UpCloud, Scaleway, AWS or Azure. One installer, three node modes:

- **hybrid**: controller and worker on one machine, the single-box default
- **controller**: API, scheduler, database, no workloads
- **agent**: workloads only, joins a controller over NATS

For a dedicated installation that I set up and run, hosted in Denmark or on your hardware, write to frederik@nordkraft.io.

---

## How it works

```
Your laptop  →  WireGuard  →  Controller  →  NATS  →  Agent nodes  →  Kata micro-VMs
```

Your WireGuard connection *is* your authentication. When you connect, the controller resolves your source IP to your public key to your account. Every container operation flows through that tunnel; the API has no public surface.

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

Add agent nodes to add capacity. The controller discovers them over NATS and places new containers by the disk each node actually has free. A Raspberry Pi 4 is enough for a controller; old laptops, mini PCs and refurbished office hardware all work as agent nodes.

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

## Built with

- **[Rust](https://rust-lang.org)** for the API, the CLI and the in-sandbox daemon
- **[WireGuard](https://wireguard.com)** for the tunnel and the identity: best-in-class encryption in the kernel
- **[Kata Containers](https://katacontainers.io)** on containerd and KVM for VM-level isolation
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
- **Isolation:** Kata Containers on KVM, each container with its own kernel and memory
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

## Why

It started with a Raspberry Pi, an old Dell OptiPlex and the idea that a cloud does not have to be a black box. The machines are recycled. The setting is, literally, a garage in Ry. And the software is written from scratch in Rust, because I wanted to understand every part of what I run.

That is Nordkraft IO: the platform. Garage Cloud is the platform in its purest and rawest form, running in the garage where it was created. No decoration, no middle layers. Recycled hardware, full transparency, Danish data, and a meter in the socket that tells the truth.

*Frederik Karlsson · Founder, Nordkraft IO | Garage Cloud Ry*
