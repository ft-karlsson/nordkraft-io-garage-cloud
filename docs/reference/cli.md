# CLI Reference

Komplet oversigt over alle `nordkraft` kommandoer.

---

## Grundlæggende brug

```bash
nordkraft [KOMMANDO] [ARGUMENTER] [FLAG]
```

Få hjælp til enhver kommando:

```bash
nordkraft help
nordkraft [KOMMANDO] --help
```

---

## Første gang: setup

```bash
nordkraft setup NKINVITE-...
```

Dit invite-token står kun i velkomstmailen. At du kan køre kommandoen fra den,
er beviset på, at adressen er din, så setup spørger ikke om mere: nøglepar
genereres lokalt, token sendes ind, og WireGuard forbindes.

---

## Container kommandoer

### deploy

Deploy en ny container.

```bash
nordkraft deploy IMAGE [FLAG]
```

**Argumenter:**

| Argument | Beskrivelse |
|----------|-------------|
| `IMAGE` | Container image (f.eks. `nginx:alpine`, `ghcr.io/user/app:v1`) |

**Flag:**

| Flag | Kort | Default | Beskrivelse |
|------|------|---------|-------------|
| `--port` | `-p` | - | Port(s) containeren lytter på (kan gentages) |
| `--env` | `-e` | - | Miljøvariabel (kan gentages) |
| `--cpu` | | `0.5` | CPU grænse i cores ⚠️ |
| `--memory` | `-m` | `512m` | Hukommelsesgrænse ⚠️ |
| `--persistence` | | `false` | Aktiver persistent storage |
| `--volume-path` | | - | Sti til persistent storage (påkrævet med --persistence) |
| `--volume-size` | | `1g` | Volumens størrelse, fx `512m`, `5g`, `10g`. Håndhæves på noden; `df` i containeren viser den |
| `--ipv6` | | `false` | Allokér global IPv6 adresse |
| `--name` | `-n` | auto | Brugerdefineret container navn |
| `--garage` | | auto | Target garage (ry, aarhus, etc.) |
| `--hardware` | | auto | Hardware præference (optiplex, raspi, mac-mini) |
| `--restart` | | node-default | Restart-politik: `always`, `unless-stopped`, `on-failure`, `never` |
| `--auto-stop` | | - | Stop efter denne tid uden shell/exec-aktivitet (`15m`, `0` = aldrig) |
| `--auto-delete` | | - | Slet denne tid efter containeren stoppede (`1h`) |
| `--max-lifetime` | | - | Stop senest denne tid efter oprettelse (`24h`) |
| `--label` | `-l` | - | Label `KEY=VALUE` (kan gentages); se `list --label` |
| `--volume-from` | | - | Fyld den nye volume med en backup-fil fra `nordkraft backup` (kræver `--persistence`) |

!!! warning "Kendte problemer"
    **CPU/Memory limits:** Disse flag er implementeret men bliver ikke anvendt endnu (bug #1). Dette bliver rettet i næste opdatering.

**Eksempler:**

```bash
# Simpel webserver
nordkraft deploy nginx:alpine --port 80

# Med miljøvariabler
nordkraft deploy myapp:v1 --port 3000 \
  --env NODE_ENV=production \
  --env API_KEY=secret123

# Med ressourcegrænser
nordkraft deploy myapp:v1 --port 3000 \
  --cpu 1.0 \
  --memory 1g

# Database med persistent storage
nordkraft deploy postgres:15 --port 5432 --persistent

# Sandbox der rydder op efter sig selv
nordkraft deploy python:3.12 --command "python worker.py" \
  --restart never --auto-stop 15m --auto-delete 1h --label workspace=ws-42
```

Se [Sandboxes](../guides/sandboxes.md) for livscyklus og labels.

---

### list

Vis alle dine containere.

```bash
nordkraft list [FLAG]
```

**Flag:**

| Flag | Beskrivelse |
|------|-------------|
| `--all` | Vis også stoppede containere |
| `--json` | Output som JSON |

**Eksempel output:**

```
NAME                              IMAGE           STATUS    IP            PORTS
app-8ade4622-fdd6-411b-afc9...   nginx:alpine    running   172.21.5.15   80/tcp
db-3fa85f64-5717-4562-b3fc...    postgres:15     running   172.21.5.16   5432/tcp
```

---

### shell

Åbn en interaktiv shell (pty) i en container.

```bash
nordkraft shell CONTAINER [-- PROGRAM ARG...]
```

```bash
nordkraft shell myapp              # /bin/sh
nordkraft shell myapp -- bash -l   # andet program
```

Virker som `kubectl exec -it`: fuld terminal, resize, `exit` lukker. Exit-koden fra shellen bliver CLI'ens.

---

### exec

Kør én kommando i en container og afslut med dens exit-kode.

```bash
nordkraft exec CONTAINER [FLAG] -- KOMMANDO [ARG...]
```

**Flag:**

| Flag | Kort | Default | Beskrivelse |
|------|------|---------|-------------|
| `--cwd` | | image-default | Arbejdsmappe i containeren |
| `--env` | `-e` | - | Miljøvariabel `KEY=VALUE` (kan gentages) |
| `--user` | | image-default | Kør som `uid[:gid]` |
| `--timeout` | | `120` | Sekunder før kommandoen dræbes (exit 124) |
| `--stdin` | | `false` | Send CLI'ens stdin til kommandoen |

```bash
nordkraft exec myapp -- ls -la /data
echo "SELECT 1" | nordkraft exec db --stdin -- psql -U app
```

---

### wait

Vent på at containerens hovedproces slutter; afslut med dens exit-kode.

```bash
nordkraft wait CONTAINER [--timeout SEKUNDER]   # default 300; exit 124 ved timeout
```

---

### logs

Vis logs fra en container.

```bash
nordkraft logs CONTAINER [FLAG]
```

**Flag:**

| Flag | Kort | Default | Beskrivelse |
|------|------|---------|-------------|
| `--lines` | `-n` | `100` | Antal linjer |
| `--follow` | `-f` | `false` | Følg logs i realtid |

**Eksempler:**

```bash
# Sidste 100 linjer
nordkraft logs myapp

# Sidste 50 linjer
nordkraft logs myapp --lines 50

# Følg logs live
nordkraft logs myapp --follow
```

---

### stop

Stop en kørende container.

```bash
nordkraft stop CONTAINER
```

Containeren stoppes men slettes ikke. Data bevares.

---

### start

Start en stoppet container.

```bash
nordkraft start CONTAINER
```

---

### restart

Genstart en container (stop + start).

```bash
nordkraft restart CONTAINER
```

!!! note "Kommer snart"
    Restart kommandoen er under udvikling. I mellemtiden: brug `nordkraft stop NAVN` efterfulgt af `nordkraft start NAVN`.

---

### rm

Slet en container permanent.

```bash
nordkraft rm CONTAINER [FLAG]
```

**Flag:**

| Flag | Beskrivelse |
|------|-------------|
| `--force` | Slet uden bekræftelse |

!!! warning "Advarsel"
    Dette sletter containeren og frigiver IP-adressen. Tag en `nordkraft backup` først, hvis du vil beholde dataene.

---

### backup

Hent en komplet kopi af containerens volume som én fil (`tar.zst`) på din egen maskine.

```bash
nordkraft backup CONTAINER [FLAG]
```

**Flag:**

| Flag | Kort | Default | Beskrivelse |
|------|------|---------|-------------|
| `--output` | `-o` | `NAVN-ÅÅÅÅMMDDTHHMM.tar.zst` | Filnavn. `-` skriver til stdout |

Filen er almindelig `tar` komprimeret med `zstd`, så du kan åbne den hvor som helst
(`zstd -dc fil.tar.zst | tar -t`). Øverst i arkivet ligger `.nordkraft/manifest.json`
med container-id, mount-sti og tidspunkt.

Kører noden på LVM, tages kopien fra et øjebliksbillede uden nedetid (`snapshot`).
Ellers kopieres den kørende volume (`live`) — stop containeren først, hvis det er en database
og du vil være sikker på en konsistent kopi.

**Eksempler:**

```bash
# Backup til en fil i den aktuelle mappe
nordkraft backup campfire

# Vælg selv filnavn
nordkraft backup campfire -o campfire-før-opgradering.tar.zst

# Direkte videre i en pipe
nordkraft backup campfire -o - | ssh nas 'cat > /backups/campfire.tar.zst'
```

---

### restore

Erstat containerens volume med indholdet af en backup-fil.

```bash
nordkraft restore CONTAINER FIL [FLAG]
```

**Flag:**

| Flag | Kort | Beskrivelse |
|------|------|-------------|
| `--yes` | `-y` | Spring bekræftelsen over |

Containeren stoppes, arkivet pakkes ud ved siden af den nuværende volume og verificeres
(sha256), og først derefter byttes mapperne. Fejler noget undervejs, rører jeg ikke den
eksisterende volume. Kørte containeren før, startes den igen bagefter.

!!! warning "Advarsel"
    Alt i volumen erstattes — også filer der ikke findes i arkivet.

**Eksempler:**

```bash
# Rul tilbage til en backup
nordkraft restore campfire campfire-20261026T1840.tar.zst

# Flyt data til en ny container (fx ved migrering) — husk miljøvariablerne,
# arkivet indeholder kun volumen
nordkraft deploy ghcr.io/basecamp/once-campfire:latest --port 3000 \
  --persistence --volume-path /rails/storage \
  --env-file campfire.env \
  --volume-from campfire-20261026T1840.tar.zst
```

---

### energy

Watt lige nu, kWh og CO₂ over et vindue: for hele kontoen eller én container.

```bash
nordkraft energy
nordkraft energy CONTAINER [--since 24h]
```

**Flag:**

| Flag | Beskrivelse |
|------|-------------|
| `--since` | Vindue: `90m`, `24h` (standard), `7d`, `30d` |
| `--json` | Rå svar fra API'et, med `method` og `hourly[]` |

Containerens watt er dens andel af nodens målte forbrug. Se [guiden](../guides/energy.md).

---

## Deklarative deployments (.nk specs)

NordKraft.io gemmer hver deployment som en `.nk` spec-fil (TOML-format) i `~/.nordkraft/deployments/`. Du kan redigere dem direkte, diff'e mod kørende containere og applicere ændringer — ligesom Kubernetes manifests, men enklere.

### init

Generér en `.nk` spec fra en kørende container.

```bash
nordkraft init <container>
```

Bruger du uden argument, får du en interaktiv vælger over kørende containere.

**Flag:**

| Flag | Beskrivelse |
|------|-------------|
| `--from-server` | Byg specen fra den config containeren blev deployet med, i stedet for fra den kørende container |

```bash
nordkraft init web --from-server
```

`--from-server` henter den gemte deploy-config fra controller'en. Det er den nøjagtige konfiguration — inklusive `volume_size`, som ikke kan aflæses fra runtime — og specen beholder serverens revisionsnummer i stedet for at starte forfra på 0.

Containere der blev deployet før config-tracking blev indført, har ingen gemt config. Der siger kommandoen det, og du bruger `nordkraft init <container>` uden flaget i stedet.

!!! tip "Mistet dine specs?"
    Se [Ny maskine / mistet config](../troubleshooting/recovery.md) for at bygge hele `~/.nordkraft` op igen.

### specs

List alle gemte deployment specs. Grøn prik = ny deployment (r0), cyan prik = opgraderet mindst én gang.

```bash
nordkraft specs
```

### diff

Sammenlign en `.nk` spec mod den kørende container og vis forskelle.

```bash
nordkraft diff <container>
```

### upgrade

Applicer spec-ændringer til den kørende container. Genbygger containeren hvis nødvendigt.

```bash
nordkraft upgrade <container>
nordkraft upgrade <container> --yes   # spring bekræftelse over
```

### edit

Åbn `.nk` spec-filen i `$EDITOR` (default: `vim`).

```bash
nordkraft edit <container>
```

### spec-set

Redigér et felt i en `.nk` spec direkte fra kommandolinjen — uden at åbne en editor. Værdier type-coerces automatisk (int → float → bool → string), og filen valideres før den gemmes, så typos fanges med det samme.

```bash
nordkraft spec-set <container> <key> <value> [--apply]
```

**Dotted key syntax:** `table.field`, fx `resources.cpu`, `deployment.image`, `network.ipv6`,
`lifecycle.restart`, `env.PORT`, `labels.team`. Under `env` og `labels` forbliver værdien tekst
(`env.PORT 8080` gemmes som `"8080"`), og et foranstillet `+`/`-` er en del af værdien. Mangler
tabellen i filen, oprettes den.

**Array operationer:** Prefix værdien med `+` for at tilføje, eller `-` for at fjerne:

```bash
# Sæt et simpelt felt
nordkraft spec-set web resources.cpu 2
nordkraft spec-set web deployment.image nginx:1.27
nordkraft spec-set web network.ipv6 true

# Tilføj/fjern fra arrays
nordkraft spec-set web network.ports +8080
nordkraft spec-set web network.ports -8080

# Redigér og applicer i én kommando
nordkraft spec-set web resources.memory 512m --apply
```

| Flag | Beskrivelse |
|------|-------------|
| `--apply` | Applicer ændringen til den kørende container med det samme |

### spec-unset

Fjern et felt fra en `.nk` spec.

```bash
nordkraft spec-unset <container> <key>
```

**Eksempel:**
```bash
nordkraft spec-unset web network.ipv6
```

### spec-delete

Slet en `.nk` spec-fil. **Dette påvirker IKKE den kørende container** — brug `nordkraft rm` separat hvis du også vil slette containeren.

```bash
nordkraft spec-delete <container>
nordkraft spec-delete <container> --yes   # spring bekræftelse over
```

| Flag | Beskrivelse |
|------|-------------|
| `-y, --yes` | Spring bekræftelsesprompt over |

!!! tip "Hvorfor bruge specs?"
    Specs er perfekte til at versionere din infrastruktur i git, genudrulle en container med de samme indstillinger, eller dele opsætninger med kollegaer. Filen `~/.nordkraft/deployments/<name>.nk` er ren TOML — commit den gerne.

---

## Netværk kommandoer

### network info

Vis dine netværksoplysninger.

```bash
nordkraft network info
```

**Output:**

```
Garage:           ry
Container subnet: 172.21.5.0/24
VPN IP:           172.20.1.5
API server:       172.20.0.254
```

---

## Ingress kommandoer (HTTPS)

### ingress enable

Aktiver HTTPS adgang til en container.

```bash
nordkraft ingress enable CONTAINER [FLAG]
```

**Flag:**

| Flag | Påkrævet | Beskrivelse |
|------|----------|-------------|
| `--subdomain` | Ja | Subdomain (f.eks. `myapp` → `myapp.nordkraft.cloud`) |
| `--port` | Nej | Target port (default: containerens port) |

**Eksempel:**

```bash
nordkraft ingress enable myapp --subdomain coolsite
# Resultat: https://coolsite.nordkraft.cloud
```

---

### ingress disable

Deaktiver HTTPS adgang.

```bash
nordkraft ingress disable CONTAINER
```

---

### ingress status

Vis ingress status for en container.

```bash
nordkraft ingress status CONTAINER
```

---

### ingress list

Vis alle dine ingress routes.

```bash
nordkraft ingress list
```

---

## Expose kommandoer (åbne porte)

Til alt, der ikke er HTTP: en database, en Kafka-broker, et TLS-endpoint med dit eget
certifikat. Se guiden [Åbne porte](../guides/expose.md).

### expose add

Åbn én port i en container mod internettet.

```bash
nordkraft expose add CONTAINER --port PORT --allow ADRESSE[,ADRESSE...] [FLAG]
```

**Flag:**

| Flag | Påkrævet | Beskrivelse |
|------|----------|-------------|
| `--port`, `-p` | Ja | Porten inde i containeren |
| `--allow`, `-a` | Ja, eller `--public` | Hvem må forbinde: offentlige IPv4-adresser eller CIDR |
| `--public` | – | Åben for alle adresser. Kræver bekræftelse |
| `--sni` | Nej | TLS-passthrough på den fælles port, rutet på hostname |
| `--name` | Nej | SNI: navnet i `<navn>.tcp.nordkraft.cloud` (ellers genereret) |
| `--hostname` | Nej | SNI: dit eget hostname (kræver DNS-bevis) |
| `--ttl` | Nej | Luk automatisk efter fx `30m`, `24h`, `7d` |
| `--dry-run` | Nej | Tjek og beskriv, åbn ingenting |

**Eksempel:**

```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7
```

```
✅ Port is open

   Address: tcp.nordkraft.cloud:10042
   Target:  pg:5432
   Status:  Open.
   Allowed: 203.0.113.7/32
   TLS:     none added — bytes are forwarded as they are. Use TLS in your service.
```

SNI-tilstand giver i stedet et navn på den fælles port:

```bash
nordkraft expose add kafka-0 --port 9093 --sni --name kafka-0 --allow 198.51.100.0/24
# Address: kafka-0.tcp.nordkraft.cloud:8443
```

---

### expose ls / show

```bash
nordkraft expose ls [CONTAINER]
nordkraft expose show CONTAINER
```

```
🔌 Public ports:

   kafka-0.tcp.nordkraft.cloud:8443  →  kafka-0:9093   Open.
      allowed: 198.51.100.0/24
   tcp.nordkraft.cloud:10042  →  pg:5432   Open.
      allowed: 203.0.113.7/32

   2 of 5 used
```

---

### expose allow

Ret hvem der må forbinde. Listen kan ikke blive tom; luk porten i stedet.

```bash
nordkraft expose allow CONTAINER [--port PORT] --add ADRESSE --rm ADRESSE
nordkraft expose allow CONTAINER --set ADRESSE,ADRESSE
nordkraft expose allow CONTAINER --public
```

`--port` kan udelades, når containeren kun har én åben port.

---

### expose rm

Luk en port. Uden `--port` lukkes alle containerens åbne porte.

```bash
nordkraft expose rm CONTAINER [--port PORT]
```

---

## Domain kommandoer (dit eget domæne)

Se også guiden [Custom domæner & HTTPS](../guides/domains.md).

### domain add

Registrér dit eget domæne til en container. Svarer med det samme og viser
de DNS-records, du skal oprette hos din udbyder.

```bash
nordkraft domain add DOMÆNE --container CONTAINER [FLAG]
```

**Flag:**

| Flag | Påkrævet | Beskrivelse |
|------|----------|-------------|
| `--container`, `-c` | Ja | Container, navn eller alias |
| `--port`, `-p` | Nej | Containerens port (default: 80) |

**Eksempel:**

```bash
nordkraft domain add mitfirma.dk --container myapp
# → viser TXT + A record · derefter automatisk verificering, HTTPS og redirect
```

---

### domain status

Vis hvor langt et domæne er: verificering, certifikat, routing.

```bash
nordkraft domain status DOMÆNE
```

---

### domain verify

Tjek dine DNS-records med det samme (mod domænets autoritative
navneservere) i stedet for at vente på næste automatiske tjek.

```bash
nordkraft domain verify DOMÆNE
```

---

### domain list

Vis alle dine domæner og deres status.

```bash
nordkraft domain list
```

---

### domain remove

Fjern et domæne — routing, certifikat og registrering ryddes op.

```bash
nordkraft domain remove DOMÆNE [--yes]
```

---

## Peer kommandoer (ekstra WireGuard-adgang)

Giv en telefon, en kollega eller en CI-runner adgang til dine containere,
uden at give dem din egen nøgle og uden adgang til API'et. Peeren får en
adresse i dit eget område (`172.20.<slot>.2-254`) og kan kun nå det, du
tillader. Den private nøgle laves lokalt; kun den offentlige sendes.

### peer add

```bash
nordkraft peer add NAVN (--all | --container CONTAINER ...) [--ports 80,443] [--callable --callable-ports 11434] [--pubkey NØGLE] [--out FIL] [--qr]
```

| Flag | Beskrivelse |
|------|-------------|
| `--all` | Må nå alle dine containere, også dem du laver senere |
| `--container`, `-c` | Må kun nå denne container (gentag flaget for flere) |
| `--ports` | Begræns de angivne containere til disse TCP-porte |
| `--callable` | Lad dine containere åbne forbindelser *til* peeren (default: de må kun svare). Kræver `--callable-ports` |
| `--callable-ports` | Med `--callable`: de TCP-porte dine containere må kalde på peeren, fx `11434`. Aldrig alle porte |
| `--pubkey` | Brug enhedens egen offentlige nøgle i stedet for at lave et nøglepar her |
| `--out`, `-o` | Skriv WireGuard-konfigurationen hertil (default `~/.nordkraft/peers/NAVN.conf`) |
| `--qr` | Vis også konfigurationen som QR-kode til WireGuard-appen (ingen ekstra værktøj) |

**Eksempler:**

```bash
nordkraft peer add anna-laptop --all
nordkraft peer add ci --container web --ports 80,443 --container db
nordkraft peer add telefon --all --qr
nordkraft peer add gpu-box --all --callable --callable-ports 11434
```

Konfigurationen importeres i WireGuard-appen på enheden, eller med
`sudo wg-quick up ~/.nordkraft/peers/NAVN.conf`. `AllowedIPs` er altid hele dit
containerområde, så en ændring af scope kræver ingen ny konfiguration; det er
noden, der håndhæver, hvad peeren må.

---

### peer list / show

```bash
nordkraft peer ls
nordkraft peer show NAVN
```

Viser adresse, scope, status, seneste handshake og de containere peeren kan
nå med deres aktuelle IP. En container, der ikke kører lige nu, vises som
*dangling*; adgangen kommer igen, når en container med det navn kører.

---

### peer allow / revoke / set / callable

```bash
nordkraft peer allow NAVN --container CONTAINER [--ports 80]
nordkraft peer revoke NAVN --container CONTAINER
nordkraft peer set NAVN --all
nordkraft peer set NAVN --only web,db
nordkraft peer callable NAVN --ports 11434     # dine containere må kalde peeren på de porte
nordkraft peer callable NAVN --off             # tilbage til default: kun svar
```

Ændringer slår igennem på få sekunder; enheden skal ikke gøre noget.

---

### peer disable / enable / rotate / rm

```bash
nordkraft peer disable NAVN     # lukker adgangen, beholder peeren
nordkraft peer enable NAVN
nordkraft peer rotate NAVN      # nyt nøglepar, samme adresse, ny konfiguration
nordkraft peer rm NAVN
```

---

## IPv6 kommandoer

### ipv6 open

Åbn firewall for containerens IPv6 adresse.

```bash
nordkraft ipv6 open CONTAINER
```

Gør containeren tilgængelig på en global IPv6 adresse.

---

### ipv6 close

Luk firewall for IPv6.

```bash
nordkraft ipv6 close CONTAINER
```

---

### ipv6 status

Vis IPv6 status.

```bash
nordkraft ipv6 status CONTAINER
```

---

### ipv6 list

Vis alle IPv6 allokeringer.

```bash
nordkraft ipv6 list
```

---

## Auth kommandoer

### auth login

Bekræft din authentication og forbindelse.

```bash
nordkraft auth login
```

**Output:**

```
✓ Sikker forbindelse etableret til Dit Navn!
```

---

### auth status

Vis detaljeret auth status.

```bash
nordkraft auth status
```

---

## Konto kommandoer

### account status

Vis din konto og en eventuel planlagt sletning.

```bash
nordkraft account status
```

---

### account delete

Slet din konto. Først sendes en 6-cifret kode til din e-mail, som du indtaster
i terminalen. Derefter er sletningen planlagt 14 dage frem, kl. 03 dansk tid:
alt virker som normalt indtil da, så du kan nå at hente det, du vil beholde
(`nordkraft backup`). Når dagen kommer, fjernes containere, volumener, backups,
domæner, WireGuard-adgang og dine oplysninger i databasen, og du får en sidste
mail. Bagefter fjerner `nordkraft reset` nøgler og konfiguration på din egen maskine.

Vil du ikke vente, springer `--now` fristen over: sletningen går i gang få
minutter efter koden, og der er ingen fortrydelsesret.

```bash
nordkraft account delete
nordkraft account delete --now                       # ingen frist
nordkraft account delete --yes                       # spring bekræftelsen over (koden kræves stadig)
nordkraft account delete --verification-id <id> --code 123456   # uden prompt, fx fra et script
```

---

### account restore

Fortryd en planlagt sletning, så længe den ikke er gået i gang.

```bash
nordkraft account restore
```

---

## System kommandoer

### status

Vis systemstatus.

```bash
nordkraft status
```

---

### nodes

Vis tilgængelige nodes. Med `--mine` vises kun de noder dine egne containere kører på, og
hardwaren bag dem: type, arkitektur, kerner, RAM og lager.

```bash
nordkraft nodes
nordkraft nodes --mine
```

---

### version

Vis CLI version.

```bash
nordkraft --version
```

---

## Alias kommandoer

Containere får automatisk UUID-navne som `app-3ada50d2-5e43-4863-b0fc-eec1f0fd56cc`. Et alias er et kort navn du selv vælger, og det kan bruges alle steder hvor en kommando forventer en container.

### alias set

```bash
nordkraft alias set <alias> <container>
```

```bash
nordkraft alias set web app-3ada50d2-5e43-4863-b0fc-eec1f0fd56cc
nordkraft logs web
nordkraft diff web
```

### alias list

```bash
nordkraft alias list
```

### alias rm

```bash
nordkraft alias rm web
```

Fjerner kun aliaset — containeren røres ikke.

!!! warning "Aliaser findes kun på din maskine"
    De ligger i `~/.nordkraft/aliases.json`, og hverken controller'en eller noderne kender dem. Mister du filen, kan de ikke genskabes — se [Ny maskine / mistet config](../troubleshooting/recovery.md).

---

## Registry kommandoer

Dit eget private image-registry kører som en container i dit subnet. Det lader dig deploye images du selv har bygget, uden at lægge dem på Docker Hub.

### registry init

```bash
nordkraft registry init
```

Deployer registry-containeren og gemmer adressen i `~/.nordkraft/registry.json`.

Registry'et er beskyttet med brugernavn og adgangskode, som `registry init` genererer og gemmer i samme fil. `nordkraft push` og `nordkraft deploy registry://…` bruger dem automatisk; platformen præsenterer kun dine egne credentials, og kun over for dit eget registry. Har du et registry fra før oktober 2026, er det åbent — kør `registry destroy` og `registry init` igen og push dine images på ny for at få et beskyttet.

!!! note "Kun dit eget registry"
    Et deploy må kun hente images fra dit eget registry (`registry://`) eller fra offentlige registries via hostnavn. IP-adresser uden for dit eget container-subnet afvises.

!!! warning "Kør kun én gang"
    Kender CLI'en ikke dit registry — fx på en ny maskine — deployer `registry init` et **nyt** ved siden af det du allerede har. Genskab i stedet `registry.json`, se [Ny maskine / mistet config](../troubleshooting/recovery.md).

### registry status

```bash
nordkraft registry status
```

Viser adresse, container og hvilke images der ligger i registry'et.

### registry list

```bash
nordkraft registry list
```

### push

```bash
nordkraft push <image>
```

Sender et lokalt image til dit registry. `nordkraft registry push` gør det samme.

```bash
docker build --platform linux/amd64 -t myapp:v1 .
nordkraft push myapp:v1
nordkraft deploy 172.21.<dit-slot>.<ip>:5001/myapp:v1 --port 3000
```

!!! tip "Byg til den rigtige arkitektur"
    Noderne kører x86_64. Bygger du på en Apple Silicon Mac uden `--platform linux/amd64`, får du et arm64-image der fejler med "exec format error" når containeren starter.

### registry destroy

```bash
nordkraft registry destroy [--force]
```

Fjerner registry-containeren og alle images i den.

---

## MCP (AI-agenter)

CLI'en har en indbygget MCP-server, så Claude Code, Claude Desktop, Cursor og
andre agenter kan styre dine containere gennem din egen WireGuard-tunnel. Se
[guiden](../guides/mcp.md) for hvad agenten kan, og hvilke regler der gælder.

### mcp install

```bash
nordkraft mcp install [--client claude-desktop|claude-code|cursor] [--print]
```

Finder de agenter der er installeret på maskinen og skriver `nordkraft`-indgangen
i deres MCP-konfiguration. Filen får en `.bak`-kopi først. `--client` begrænser
til én agent (og opretter filen hvis den mangler), `--print` skriver kun
JSON-snippet'et ud til manuel opsætning.

### mcp doctor

```bash
nordkraft mcp doctor
```

Tjekker i ét hug: er `setup` kørt, svarer API'et gennem tunnelen, hvilken binær
agenterne starter, og har hver agent indgangen. Exit-kode 1 hvis noget mangler.

### mcp

```bash
nordkraft mcp
```

Selve serveren: MCP over stdin/stdout. Den startes af agenten, ikke af dig.

---

## Forbindelse

### setup

```bash
nordkraft setup NKINVITE-...
```

Førstegangsopsætning: genererer et nyt WireGuard nøglepar lokalt, claimer dit token, skriver konfigurationen og rejser tunnelen. Se [Installation](../installation.md).

### connect / disconnect

```bash
nordkraft connect
nordkraft disconnect
```

Rejser eller lukker tunnelen med den config der allerede ligger i `~/.nordkraft/wg.conf`.

### reset

```bash
nordkraft reset [--force]
```

!!! danger "Fjerner al lokal konfiguration"
    `reset` lukker tunnelen og sletter `~/.nordkraft` — inklusive din private nøgle, dine specs og dine aliaser. Dine containere bliver ikke rørt, men du skal bruge en ny token for at komme på igen. Tag en kopi først.

---

## Opdatering

### update

```bash
nordkraft update
nordkraft update --check
```

Henter nyeste release og erstatter binary'en. `--check` viser kun om der er en nyere version. Din konfiguration i `~/.nordkraft/` røres ikke.

CLI'en minder selv om det: findes der en nyere version, slutter enhver kommando med én linje, `💡 nordkraft X is available … Update with: nordkraft update`. Opslaget sker højst én gang i døgnet (cache i `~/.nordkraft/update-check.json`), sender ingen kontodata og vises aldrig i `--json`, i en pipe eller i MCP-serveren. `NORDKRAFT_NO_UPDATE_CHECK=1` slår det fra.

---

## Globale flag

Disse flag virker på alle kommandoer:

| Flag | Beskrivelse |
|------|-------------|
| `--help` | Vis hjælp |
| `--json` | Output som JSON |
| `--quiet` | Minimal output |
| `--verbose` | Detaljeret output |

---

## Exit koder

| Kode | Betydning |
|------|-----------|
| `0` | Succes |
| `1` | Generel fejl |
| `2` | Ugyldig kommando/argumenter |
| `3` | Authentication fejl |
| `4` | Netværksfejl |
| `5` | Container ikke fundet |
