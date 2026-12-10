# Hvad er nyt

Ændringer på platformen, nyeste først. Versionsnumrene følger CLI'en — server-binæren udgives sammen med den.

---

## December 2026 — v0.3.68

**Første rettelse til overvågningen, og en besked der nu også kommer efter genstart**

Det første minut, v0.3.67 kørte i produktion, meldte den alle tretten containere som
stoppede, selv om deres tal kom ind som de skulle, og åbnede tretten falske alarmer. Årsagen
sad i opslaget mod containerd: listen over kørende processer lader container-id'et stå tomt
og lægger det i procesfeltet i stedet, så ingen container fandt sin proces. Nu slås der op på
det felt, der er udfyldt. Alarmerne lukkede sig selv i samme øjeblik rettelsen kørte, og de
minutrækker, der blev skrevet forkert, er rettet i databasen.

Beskeden fra v0.3.66, når firewallen ikke svarer, havde et hul: rettelsen i den situation er
et nyt certifikat og en genstart af controlleren, men den nye proces vidste ikke, at den havde
været i et udfald, så beskeden om at firewallen var tilbage kom aldrig. Udfaldet skrives nu i
en lille fil ved siden af controlleren, og en genstartet controller læser den og sender
"tilbage"-beskeden, når firewallen svarer igen.

---

## December 2026 — v0.3.67

**Platformen holder nu selv øje med sig selv**

Indtil nu kunne en node holde op med at svare i fem minutter uden at nogen fik det at vide,
og en container, der genstartede i ring, så bare ud til at køre. Det er fundamentet, der
manglede, før afregning giver mening: man kan ikke tage penge for noget, man ikke kan se.

Hver node rapporterer nu, én gang i minuttet, hvad hver container bruger — CPU-tid,
hukommelse, antal processer og bytes ind og ud af containerens eget netkort — og hvilken
tilstand den er i. Controlleren gemmer minutterne i syv dage og timerne for altid, og den er
det ene sted, der afgør, om noget er galt. Når det er, får jeg én push-besked, og én mere når
det er i orden igen: node tavs, disk ved at løbe fuld, container genstarter i ring, container
nede selv om den burde køre, container stoppet i en måned. Et enkelt tabt hjerteslag giver
ingen besked, for næste hjerteslag bærer sandheden igen.

Tallene er tællere og tilstande, aldrig indhold. De bruges til drift, og timerækkerne er det,
en fremtidig afregning læser: minutter kørende gange den tildelte vCPU og RAM, og volumen så
længe den findes. Målt CPU og hukommelse kommer aldrig på regningen.

Småt, men vigtigt: `nordkraft stop` og `nordkraft start` skriver nu ønsket tilstand i
databasen, så en stoppet container ikke forveksles med en nedbrudt. Og `GET /api/health` på
controlleren svarer 200, så noget uden for den kan opdage, hvis den selv dør.

---

## December 2026 — v0.3.66

**Besked til mig, når firewallen ikke svarer**

Natten til den 6. december fornyede firewallen sit eget certifikat, og controlleren, der kun
stoler på netop det certifikat, kunne ikke tale med den i 13 timer. Imens lå `nordkraft expose`
og egne domæner stille: ingenting gik i stykker for kørende containere, men nye porte og nye
domæner blev ikke sat op, og jeg opdagede det først ved næste udrulning. Det må ikke ske stille
igen.

Controlleren holder derfor nu øje med hvert kald til firewallens API. Fejler kaldene uafbrudt i
mere end 15 minutter, får jeg én push-besked med den sidste fejl og det første, jeg skal tjekke;
når de lykkes igen, får jeg én besked om det. Et enkelt fejlet kald eller en kort genstart af
firewallen giver ingen besked, kun journalen. Mens firewallen ikke svarer, prøver controlleren
selv én gang i minuttet, så både fristen og genopretningen opdages inden for et minut, også når
ingen ellers har brug for den.

---

## December 2026 — v0.3.65

**Se hardwaren bag dine containere**

`nordkraft nodes --mine` viser de noder, dine containere kører på, og hvad maskinen er: type,
arkitektur, kerner, RAM og lager, sammen med lokation, garage og elprisområde og hvilke af dine
containere der ligger på den. MCP-serveren har fået det samme som værktøjet `get_node_info`, så din
agent kan svare på, hvad dine ting faktisk kører på.

Svaret er bevidst smalt: kun noder, hvor du selv har en container, og ingen adresser, kapacitet
eller noget om andre kunders placering. Bag det ligger `GET /api/nodes/mine`.

---

## December 2026 — v0.3.64

**Onboarding: hvis adgangskode, og en påmindelse når CLI'en er bagud**

To gange har en ny kunde siddet fast ved `Password:` under `nordkraft setup` og tastet en
adgangskode, der ikke findes. Prompten siger nu selv, hvad den vil have, `🔐 Password for this Mac
(the one you log in with):`, og lige før det første trin, der kræver administratorrettigheder, står
der én gang hvad man skal taste, og at intet vises imens. Bliver adgangskoden afvist, forklarer
fejlen det samme i stedet for sudo's `3 incorrect password attempts`, og `setup` siger, at
opsætningen er gemt og `nordkraft connect` tager den derfra; tokenet er allerede brugt og skal ikke
bruges igen. Det gælder alle steder CLI'en og installationsscriptet kalder `sudo`.

CLI'en siger nu også til, når der findes en nyere version: én linje efter kommandoen,
`💡 nordkraft 0.3.65 is available (you have 0.3.64). Update with: nordkraft update`. Opslaget sker
højst én gang i døgnet mod GitHub, sender ingen kontodata, venter højst et øjeblik og vises aldrig i
`--json`, i en pipe eller i MCP-serveren. `NORDKRAFT_NO_UPDATE_CHECK=1` slår det fra.
`nordkraft update` sammenligner desuden versioner numerisk, så en lokal udviklingsbygning ikke
tilbydes en "opdatering" til en ældre udgave.

---

## December 2026 — v0.3.63

**Vedligehold: opdaterede afhængigheder og firewall-tjek**

Ingen nye kommandoer i denne udgave. Server-binæren og CLI'en er bygget med opdaterede
biblioteker efter en gennemgang af sikkerhedsmeddelelser: TLS-stakken (rustls, webpki og
rodcertifikater), den indbyggede OpenSSL (3.6.3), HTTP-klienten (reqwest 0.12), Postgres-driveren
(sqlx 0.8.6), NATS-klienten og DNS-opslaget til egne domæner (hickory 0.26). 39 af 42 kendte
meddelelser er dermed lukket; de tre tilbageværende rammer kode, platformen ikke bruger.

Controlleren logger nu ved start, hvilken version af firewallens REST API-pakke den taler med, og
advarer, hvis pakken mangler (det sker ved hver pfSense-opgradering) eller afviger fra den version,
udgaven er afprøvet mod (v2.11.1 på pfSense Plus 26.07.2). Den delte SNI-frontend til
`nordkraft expose --sni` flyttes nu med, hvis porten ændres i konfigurationen, i stedet for at blive
genbrugt på den gamle port. Node-installeren henter Kata Containers 4.4.0 (Go-runtime-pakken).

---

## December 2026 — v0.3.62

**Åbne porte: `nordkraft expose`**

En container kan nu få én port åbnet mod internettet til det, der ikke er HTTP: en database,
en Kafka-broker, et TLS-endpoint med dit eget certifikat.

```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7
# tcp.nordkraft.cloud:10042, kun for den adresse
```

Der er to tilstande. Port-tilstand giver en port for sig selv og virker med al TCP.
SNI-tilstand (`--sni`) deler én port og ruter på hostname; containeren holder selv
certifikatet, og platformen kan ikke læse trafikken.

Platformen er privat som udgangspunkt, så en åben port skal sige, hvem der må forbinde:
`--allow` er påkrævet. Alle andre bliver afvist i firewallen, før de når din container. Vil du
åbne for alle, hedder det `--public`, og det skal bekræftes. `--ttl 24h` lukker porten igen af
sig selv. Stopper du containeren, lukkes porten og åbner på samme adresse, når den starter;
fjerner du containeren, lukkes dens porte. Op til 5 åbne porte er med i planen. Se guiden
[Åbne porte](guides/expose.md).

`nordkraft ipv6 open` har fået samme model: `--allow <IPv6>` eller `--public`. Regler, der
allerede er åbne, er uændrede.

Rettet undervejs:

- `nordkraft ingress enable --mode tcp` har aldrig kunnet oprette noget (forespørgslen
  passede ikke til firewallens API). Den peger nu på `expose`.
- `nordkraft rm` lod en containers HTTPS-ingress stå tilbage. Nu fjernes den sammen med
  containeren.
- `nordkraft ipv6 ports` lod de gamle porte stå åbne, og `ipv6 close` kunne ramme en forkert
  firewall-regel, når andre regler var blevet slettet i mellemtiden. Regler findes nu på deres
  beskrivelse.

For den, der selv driver platformen: se `setup/EXPOSE.md`. Certifikatet på pfSense-API'et kan
nu verificeres (`PFSENSE_CA_CERT`).

---

## November 2026 — v0.3.60

**Energi: små tal, dansk tid, et regnskab per node**

`nordkraft energy` viser decimaler under 10 Wh og 10 g, så en container på en halv watt ikke
står som "0", og timebjælkerne vises i dansk tid i stedet for UTC. Forklaringen under tallene
er skrevet om i almindelige ord. Platformen gemmer nu sit eget time-regnskab per node
(`node_energy_hourly`), uafhængigt af kundekonti: 24 rækker per node per døgn, som bliver
stående når konti kommer og går.

`nordkraft nodes` og `/api/nodes` svarer nu ud fra nodetabellen med online/offline fra
agenternes heartbeats og CPU-målinger de seneste 3 minutter, så en node med nedlagt agent
står som offline i stedet for at forsvinde fra listen. Hver node har fået navn, sted, garage,
prisområde og tidspunktet for seneste måleraflæsning med i svaret.

---

## November 2026 — v0.3.59

**Persistence kan slås til bagefter**

En container deployet uden `--persistence` kan nu få en volume med `storage.persistence` i
specen og `nordkraft upgrade`; før blev feltet ignoreret, og containeren kom tilbage uden
volume. Lå der allerede data på stien, fordi billedet selv havde erklæret den som `VOLUME`,
følger de med over. `nordkraft diff` viser nu også ændringer i `storage.*`, så en større
`volume_size` alene er nok til en `upgrade`. Persistence kan ikke slås fra med `upgrade` –
volumen rummer containerens data. Se
[storage-guiden](guides/storage.md#slå-persistence-til-senere).

Stier, et billede erklærer som `VOLUME`, fik indtil nu en anonym volume fra runtimen på nodens
disk, uden for både volume-grænsen og containerens eget filsystem, og hver `upgrade` efterlod
en. Nu er de et tmpfs inden for containerens hukommelsesgrænse, medmindre `--volume-path`
peger på dem. `nordkraft container inspect` meldte desuden persistence for alle containere;
nu kun for dem med en volume.

To småting i CLI'en: `nordkraft deploy --json` gemte ingen `.nk`-spec, så en `spec-set` bagefter
fandt ingen (det ramte MCP-serveren, som altid bruger `--json`). Og `nordkraft init` tog
containerens `HOSTNAME` med i specen, så `diff` viste en ændring efter hver `upgrade`.

---

## November 2026 — v0.3.58

**En node loves ikke mere disk, end den har**

Noderne melder nu deres diskplads til controlleren, og en deploy lander kun på en node med
plads til den: summen af volumenstørrelser på noden plus den nye volume skal holde sig inden
for disken, og der skal være plads til containerens eget filsystem. Er der ingen node med
plads, afvises deployet med en linje per node om hvorfor, i stedet for at fejle senere på
noden. Det samme tjek gælder, når en volume gøres større med `nordkraft upgrade`.

---

## November 2026 — v0.3.57

**Containerens eget filsystem har også en grænse**

Volumens størrelse blev håndhævet i v0.3.56, men det, en container skrev uden for sin volume,
lå stadig uden grænse på nodens disk. Nu får hver container et flygtigt filsystem på fast
4 GB: `df -h /` inde i containeren viser det, og skrivninger ud over det fejler i den
container alene. Volumen er uændret og stadig det rette sted til data, der skal overleve
`nordkraft upgrade`. Eksisterende containere får grænsen ved næste `upgrade`. Se
[storage-guiden](guides/storage.md#containerens-eget-filsystem).

`nordkraft container inspect` viser nu containerens miljøvariabler, også dem billedet selv
sætter; tidligere var listen tom på grund af en begrænsning i den gamle nerdctl.

---

## November 2026 — v0.3.56

**Volumens størrelse gælder nu**

`--volume-size` var indtil nu kun et tal i regnskabet: selve volumen lå på nodens disk uden
grænse, og `df` inde i containeren viste hele nodens disk. Nu håndhæver noden størrelsen med
XFS-projektkvoter. `df -h` viser den valgte størrelse, og skrivninger ud over den fejler i den
volume alene. Størrelsen hæves med `storage.volume_size` i `.nk`-specen og `nordkraft upgrade`,
og en ændring via `upgrade` tæller nu korrekt i planens storage.

`nordkraft list` og `nordkraft container inspect` viser `Disk: brugt / størrelse` for containere
med en volume; `nordkraft ui` viser det under *Describe*, og API-svarene har et `volume`-felt,
som MCP-værktøjerne også får med. Se [storage-guiden](guides/storage.md#størrelse).

---

## November 2026 — v0.3.53

**Lad en AI-agent styre dine containere**

`nordkraft mcp` er en MCP-server indbygget i CLI'en. `nordkraft mcp install` lægger den ind i
Claude Desktop, Claude Code og Cursor på din maskine; derefter kan agenten liste, inspicere,
deploye, opgradere og give dine containere en HTTPS-adresse, med de samme funktioner CLI'en selv
bruger, gennem din egen WireGuard-tunnel og uden API-nøgle. Porte er påkrævede ved deploy,
`dry_run` viser forespørgslen før den sendes, og `remove_container` kræver en bekræftelse.
`nordkraft mcp doctor` tjekker setup, tunnel, API og agent-konfigurationer. Se
[guiden](guides/mcp.md).

Samtidig kan `spec-set` og `spec-unset` nu sætte og fjerne `env.*`, `labels.*` og `lifecycle.*`,
og opretter tabellen i `.nk`-filen hvis den mangler. Værdier under `env` og `labels` forbliver
tekst, så `env.PORT 8080` bliver `"8080"`.

---

## November 2026 — v0.3.52

**Peers dine containere må kalde**

Hidtil gik trafikken til en peer kun én vej: peeren måtte nå dine containere, containerne måtte
svare. `nordkraft peer add … --callable --callable-ports 11434` (eller `nordkraft peer callable
NAVN --ports 11434`) vender det for én peer ad gangen: dine egne containere må åbne forbindelser
til den, kun TCP og kun på de porte du nævner. Porte er ikke valgfri, så SSH og admin-API'er på
din maskine er aldrig med i købet. Det er lavet til én ting: en sandbox hos Nordkraft, der skal tale med
en sprogmodel på en GPU-maskine du selv har peeret ind. Stadig kun dine containere, stadig kun den
ene peer; default er uændret. Se [guiden](guides/peers.md#lad-dine-containere-kalde-en-peer).

---

## November 2026 — v0.3.51

**Watt og CO₂ per container**

`nordkraft energy` viser hvad dine containere trækker lige nu, og kWh og gram CO₂ over det
vindue du vælger. `nordkraft ps` får en `Power:`-linje. Noden måles ved stikkontakten; hver
container får sin andel af målingen, fordelt efter reserveret vCPU og brugt CPU-tid, og CLI'en
siger hver gang at det er en fordeling. CO₂ bruger Energinets 5-minutters tal for DK1/DK2.
Måleren læses af en lille daemon, `nordkraft-meterd` (Shelly over Bluetooth eller LAN, NETIO
PDU'er), og mangler en måling, mangler minuttet i stedet for at blive gættet. Se
[guiden](guides/energy.md).

---

## Oktober 2026 — v0.3.45

**`start` med `?wait=true`**

Samme kontrakt som `deploy`: svaret kommer først når runtime melder containeren `Up`, så en `exec`
lige efter virker. Uden flaget er start som før (fire-and-forget over NATS). Fundet da Mastra-
provideren genstartede en sandbox som `auto_stop` havde stoppet, og den første kommando ramte
Kata-shim'en før containeren var registreret. Provideren bruger nu `start?wait=true` og en
readiness-probe (`exec true`) før den melder sandboxen klar.

**Fejl fra runtime ser ud som fra en shell**

En kommando der ikke findes gav containerd's fulde fejl med Go-backtrace i stderr og WARN i
noden's journal. Nu: `sh: x: not found`, exit 127 (126 ved permission denied), og kun debug i loggen.

---

## Oktober 2026 — v0.3.44

**`exec` holder sin timeout — også på tværs af noder**

En `exec` mod en container på en anden node end controlleren ignorerede `timeout_s`; `sleep 10`
med timeout 2 kørte alle 10 sekunder. Rettet, og e2e-testen kører nu også relæ-vejen.

**`deploy` med `"wait": true`**

Svarer først når containeren kører og `exec` virker. Uden flaget er deploy som før: svar med det
samme, hent status med `nordkraft list`. Fundet med den første Mastra-provider mod garagen.

---

## Oktober 2026 — v0.3.43

**Shell og exec i dine containere**

`nordkraft shell myapp` giver dig en rigtig terminal i containeren, `nordkraft exec myapp -- cmd`
kører én kommando og afslutter med dens exit-kode. Begge er bygget som `kubectl exec`:
én strøm over WireGuard, som controlleren sender uændret videre til den node containeren
kører på, og som noden kobler direkte på containerd. Ingen ekstra login — netværket er
adgangskontrollen. Virker ens for Kata og runc.

Til scripts og orkestratorer findes det samme som `POST /containers/{id}/exec` (bufferet,
med `cwd`, `env`, `stdin`, `timeout_s`) og som WebSocket på `/containers/{id}/stream`.

**Livscyklus i spec'en**

En container kan nu rydde op efter sig selv. I `.nk`-spec'en eller som flag på `deploy`:

```toml
[lifecycle]
restart      = "never"   # always | unless-stopped | on-failure | never
auto_stop    = "15m"     # stop efter 15 min uden shell/exec-aktivitet
auto_delete  = "1h"      # slet 1 time efter stop
max_lifetime = "24h"     # stop senest 24 timer efter oprettelse

[labels]
workspace = "ws-42"
```

`nordkraft list --label workspace=ws-42` finder dem igen, og `nordkraft wait myjob` venter på
at et job bliver færdigt og giver dig dets exit-kode. Se [Sandboxes](guides/sandboxes.md).

**Til dig der bygger selv:** `protobuf-compiler` er nu en build-afhængighed (containerd's gRPC-bindings).

---

## Oktober 2026 — v0.3.42

**Privat registry med adgangskode**

`nordkraft registry init` opretter nu et registry der kræver brugernavn og adgangskode.
CLI'en genererer dem, gemmer dem i `~/.nordkraft/registry.json` og bruger dem selv ved
`push` og `deploy registry://…`. Når platformen henter et image fra dit registry, sker
det med dine credentials og kun dem — intet andet registry får dem præsenteret.

Har du et registry fra før? Det er stadig åbent og virker som hidtil. Vil du have det
beskyttet: `nordkraft registry destroy`, `nordkraft registry init`, og push dine images
igen.

**Hvor må et image komme fra?**

Et deploy accepterer nu kun images fra dit eget registry (`registry://`) eller fra
offentlige registries angivet med hostnavn. IP-adresser uden for dit eget
container-subnet afvises, før noget bliver rørt. Platformen henter dermed kun images
på dine vegne fra steder du selv råder over.

---

## September 2026 — v0.3.41

**Brug dit eget domæne**

Peg dit eget domæne direkte på en container. Du opretter to DNS-records hos
din udbyder — resten sker automatisk: ejerskabet bekræftes mod domænets
autoritative navneservere, et rigtigt Let's Encrypt-certifikat udstedes og
fornys af sig selv, `http://` omdirigeres til `https://`, og platformen
holder løbende øje med at routing og certifikat er som de skal være.

```bash
nordkraft domain add mitfirma.dk --container myapp
nordkraft domain status mitfirma.dk   # følg med: pending_dns → … → active
```

Domænet matches præcist (aldrig wildcards), intet routes før ejerskabet er
bevist, og holder domænet op med at pege på platformen, ryddes der
automatisk op. Typisk live 5–30 minutter efter dine DNS-records er oprettet.

Ny guide: [Custom domæner & HTTPS](guides/domains.md). Første domæne i
drift: [garagecloud.dk](https://garagecloud.dk) — som selvfølgelig selv
kører på platformen.

---

## September 2026 — v0.3.38 → v0.3.40

**Genskab din opsætning fra serveren**

```bash
nordkraft init <container> --from-server
```

Controller'en gemmer den config hver container blev deployet med. `--from-server` bygger din `.nk` spec ud fra den i stedet for fra den kørende container — det giver den nøjagtige konfiguration, inklusive `volume_size` som ikke kan aflæses fra runtime, og specen beholder serverens revisionsnummer.

Ny guide: [Ny maskine / mistet config](troubleshooting/recovery.md) — hvad der ligger i `~/.nordkraft`, hvad der kan genskabes hvorfra, og hvordan du kommer tilbage efter et maskinskifte.

**Rigtige ressourcegrænser**

`nordkraft init` skrev tidligere standardværdier (0.5 cpu / 512m) når den ikke kunne aflæse containerens faktiske grænser. Nu læses de dér hvor runtime rent faktisk håndhæver dem — og kan de ikke læses, siger CLI'en det i stedet for at gætte.

**Installation og opdatering**

- Installationsscriptet virker nu på en ny Apple Silicon Mac, hvor `/usr/local/bin` ikke findes i forvejen
- `nordkraft connect` og `nordkraft disconnect` virker uanset hvordan din PATH er sat op
- `nordkraft update` henter fra det rigtige repository

**Dokumentation**

Dokumentationen er flyttet ind i samme repository som koden, otte kommandoer der aldrig havde været dokumenteret er kommet med (`alias`, `registry`, `push`, `setup`, `connect`, `disconnect`, `reset`, `update`), og et par forkerte adresser i fejlfindingen er rettet.

---

## Juli 2026

Sikkerhedsopdatering i controller'en.

---

## April 2026 — v0.3.33 → v0.3.37

**Deklarative deployments**

Dine containere kan nu beskrives i en `.nk` spec, som du redigerer og anvender fra CLI'en:

```bash
nordkraft init web
nordkraft spec-set web resources.memory 1g
nordkraft diff web
nordkraft upgrade web
```

`upgrade` bevarer IP og volumes — containeren genstarter med den nye konfiguration i stedet for at blive deployet forfra.

**Privat registry**

`registry://` resolver nu til dit eget private image-registry, så dine egne images kan bruges direkte i et deploy uden at gå omvejen om en offentlig registry.

**Stabilitet**

- Deployments der fejler, bliver vist med årsagen i stedet for at forsvinde fra listen
- Logs fra agenten er tilgængelige mens et deployment kører
- Rettet en race condition i deployment-flowet

---

## Marts 2026

Platformen blev open source. CLI og controller/agent samlet i ét repository, og routing bliver nu forligt med databasen ved opstart, så ruter overlever en genstart af controller'en.

---

## Februar 2026

Mark I-testen afsluttet: zero-trust authentication med WireGuard, Kata VM-isolation, dual-stack IPv4/IPv6, persistent storage, HTTPS ingress og multi-node orkestrering via NATS.
