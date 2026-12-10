# Nordkraft IO

**Sikre containere og sandboxes. På hardware, du kan pege på.**

Velkommen til dokumentationen for Nordkraft IO, i daglig tale bare Nordkraft: en lille, rå og
kraftfuld dansk cloud-platform til sikre containere og sandboxes til AI. Open source, skrevet fra
bunden i Rust.

Tre navne, én stak:

- **Nordkraft IO** er platformen. Det er den, denne manual beskriver.
- **Garage Cloud** er produktet, du kan prøve i dag: Nordkraft IO i sin reneste og råeste form, på
  genbrugte Dell-servere i garagen i Ry, hvor platformen blev skabt. Tidlig adgang på
  [cloud.nordkraft.io](https://cloud.nordkraft.io).
- **Nordkraft Cloud** er firmaet bag, og det, virksomheder og teams køber, når Garage Cloud ikke er
  nok: Nordkraft IO som dedikeret cloud, hostet og driftet i Danmark, eller installeret på jeres egen
  infrastruktur.

Idégrundlaget står på [nordkraft.io](https://nordkraft.io).

!!! note "Tidlig adgang"
    Platformen kører i produktion i Garage Cloud Ry, og signup sker via invitation.
    Skriv til mig, hvis du er interesseret.

!!! success "Mark II er klar (december 2026)"
    Syv ting, platformen gør godt:

    - ✅ **Isolerede containere** - hver container i sin egen Kata micro-VM med egen kerne
    - ✅ **Privat som udgangspunkt, udgivet med én kommando** - HTTPS-ingress, [eget domæne](guides/domains.md) og [åbne porte](guides/expose.md) med allowlist
    - ✅ **Sandboxes til agenter** - [shell, exec og livscyklus](guides/sandboxes.md) i containerens spec
    - ✅ **MCP-server indbygget** - `nordkraft mcp install` giver [Claude Code, Claude Desktop og Cursor](guides/mcp.md) dine værktøjer gennem din egen tunnel
    - ✅ **Overvågning** - hvert minut, med besked når noget er galt, og `nordkraft nodes --mine` viser hardwaren bag dine containere
    - ✅ **Dit, og til at tage med** - `.nk`-specs med `diff` og `upgrade`, privat registry, [backup og restore](guides/storage.md), kvoter på volumes, [peers](guides/peers.md)
    - ✅ **Watt og CO₂ per container** - [målt ved væggen](guides/energy.md), med Energinets tal for strømmen lige nu

    Se hele listen i [Hvad er nyt](changelog.md).

---

## Hvad lægger jeg vægt på?

Container hosting med fokus på:

- **Enkelthed** - udgiv apps med én kommando, uden Kubernetes og uden reverse-proxy-labyrint
- **Sikkerhed** - WireGuard er din identitet, Kata-isolation er standard, og intet er offentligt før du siger til
- **Bæredygtighed** - genbrugt hardware, grøn strøm og eksisterende bygninger; hver watt måles
- **Gennemsigtighed** - platformen er open source, og du kan køre den selv. Koden ligger på [github.com/ft-karlsson/nordkraft-io-garage-cloud](https://github.com/ft-karlsson/nordkraft-io-garage-cloud)

---

## Kom hurtigt i gang

### 1. Installer CLI

```bash
# macOS / Linux
curl -fsSL https://cloud.nordkraft.io/install.sh | sh
```

### 2. Forbind til VPN

Import din WireGuard-konfiguration (signup: [cloud.nordkraft.io](https://cloud.nordkraft.io)) og forbind.

### 3. Verificer forbindelse

```bash
nordkraft auth login
```

### 4. Deploy din første container

```bash
nordkraft deploy nginx:alpine --port 80
```

**Det var det!** Din container kører nu i sin egen micro-VM på dansk hardware.

[→ Fuld guide: Din første container](getting-started.md)

!!! note "Er den så tilgængelig online?"
    Nej. Den er ikke offentligt tilgængelig på internettet endnu. Du kan nå den via WireGuard på dens lokale IP-adresse.
    Du skal specifikt bede om at åbne den for "verden" med ingress. Se [Gør den tilgængelig fra internettet](getting-started.md#deploy-pacman).

### 5. Se din container

Find containerens IP-adresse:
```bash
nordkraft list
```

Output:
```
📦 Fetching containers...
🐳 1 container(s):
  NAME: app-ac75ce48-2771-462a-9b87-a0eaa46adb05
    Image: docker.io/library/nginx:alpine
    Status: Up 2 days
    IPv4: 172.21.1.34
    Ports: 80/tcp
    Created: 2 days ago
```

Åbn i browser (mens du er på VPN):
```bash
# Eller åbn direkte i browser
open http://172.21.1.34
```

🎉 **Du ser nu din container på Nordkraft IO!**
---

## Populære guides

| Guide | Beskrivelse |
|-------|-------------|
| [Din første container](getting-started.md) | Fra nul til kørende container på 30 minutter |
| [Installation](installation.md) | CLI + VPN setup |
| [CLI Reference](reference/cli.md) | Alle kommandoer |
| [Databaser](guides/databases.md) | PostgreSQL, MySQL, Redis |
| [HTTPS & Domæner](guides/domains.md) | Automatisk TLS certifikat |
| [Sandboxes](guides/sandboxes.md) | Shell, exec og livscyklus til agenter |
| [AI-agenter (MCP)](guides/mcp.md) | Lad Claude Code eller Cursor styre dine containere |

---

## CLI hurtigreference

| Handling | Kommando |
|----------|----------|
| Deploy container | `nordkraft deploy IMAGE --port PORT` |
| Deploy med IPv6 | `nordkraft deploy IMAGE --port PORT --ipv6` |
| Se containere | `nordkraft list` |
| Se logs | `nordkraft logs NAVN` |
| Stop container | `nordkraft stop NAVN` |
| Start container | `nordkraft start NAVN` |
| Slet container | `nordkraft rm NAVN` |
| Aktiver HTTPS | `nordkraft ingress enable NAVN --subdomain X` |
| Åbn IPv6 firewall | `nordkraft ipv6 open NAVN` |
| Se IPv6 status | `nordkraft ipv6 status NAVN` |
| Shell i container | `nordkraft shell NAVN` |
| Kør én kommando | `nordkraft exec NAVN -- CMD` |
| Watt og CO₂ | `nordkraft energy` |

[→ Fuld CLI reference](reference/cli.md)

---

## Brug for hjælp?

- **Email:** frederikkarlsson@me.com
- **GitHub Issues:** [github.com/ft-karlsson/nordkraft-io-garage-cloud/issues](https://github.com/ft-karlsson/nordkraft-io-garage-cloud/issues)

---

<small>
Nordkraft IO - Bygget i Ry, Danmark 🇩🇰<br>
Kører på genbrugt / refurbished Dell og Raspberry Pi hardware.
</small>
