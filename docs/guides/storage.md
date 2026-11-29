# Persistent Storage

## Quick start

```bash
# Deploy med persistent storage
nordkraft deploy postgres:15 --port 5432 --persistence --volume-path /var/lib/postgresql/data
```

`--persistence` giver containeren én volume, der monteres på `--volume-path` og overlever
genstarter og `nordkraft upgrade`. Data ligger på den node containeren kører på.

!!! note "Mark I"
    I Mark I er storage uencrypteret. LUKS-krypteret storage kommer i Mark II.

## Størrelse

`--volume-size` sætter volumens størrelse (standard `1g`; fx `512m`, `5g`, `10g`). Noden
håndhæver den: `df -h` inde i containeren viser netop den størrelse, og skrivninger ud over
den fejler med `ENOSPC` i den volume alene. Størrelsen tæller med i din plans samlede storage.

```bash
nordkraft deploy ghcr.io/basecamp/once-campfire:latest --port 3000 \
  --persistence --volume-path /rails/storage --volume-size 5g

nordkraft list                         # Disk: 9 MB / 5.0 GB
nordkraft container inspect campfire   # Disk: 9 MB / 5.0 GB (0%) on /rails/storage
```

Det samme står i `nordkraft ui` under *Describe* og i API-svarenes `volume`-felt.

**Gør den større** med `storage.volume_size` i `.nk`-specen og `nordkraft upgrade`:

```bash
nordkraft spec-set campfire storage.volume_size 10g
nordkraft upgrade campfire
```

Containeren genstarter, data bliver. En volume kan også gøres mindre, men er den allerede
større end den nye grænse, fejler skrivninger indtil der er ryddet op.

## Slå persistence til senere

En container, der blev deployet uden `--persistence`, kan få en volume bagefter: sæt
`storage.persistence` og `storage.volume_path` (og eventuelt `storage.volume_size`) i specen
og kør `nordkraft upgrade`.

```bash
nordkraft spec-set app storage.persistence true
nordkraft spec-set app storage.volume_path /data
nordkraft upgrade app
```

Har billedet selv erklæret stien som `VOLUME`, og har containeren allerede skrevet data der,
følger de med over i den nye volume. Den modsatte vej går ikke: persistence kan ikke slås
fra med `upgrade`, for volumen rummer containerens data. Skal volumen væk, så fjern
containeren.

## Containerens eget filsystem

Alt, hvad containeren skriver uden for sin volume (`/tmp`, logfiler, en sti appen ikke blev
bedt om at lægge på volumen), lander i containerens eget, flygtige filsystem. Det forsvinder
ved `nordkraft upgrade`, og det er begrænset til **4 GB per container** – `df -h /` inde i
containeren viser den grænse, og skrivninger ud over den fejler med `ENOSPC`. Data, der skal
overleve og vokse, hører til på volumen.

Stier, som billedet selv erklærer som `VOLUME` (fx `/var/lib/postgresql/data` i `postgres`), men som ikke er
containerens volume, er et tmpfs: det tæller med i containerens hukommelsesgrænse og tømmes,
hver gang containeren starter. Skal data der blive, så peg `--volume-path` på stien.

## Backup og gendannelse

En backup er hele volumen som én fil på din egen maskine. Jeg gemmer ingen kopier på
platformen — filen er din, og du bestemmer hvor den ligger.

```bash
# Hent en komplet kopi af volumen
nordkraft backup campfire
# → ./campfire-20261026T1840.tar.zst

# Læg den tilbage i samme container
nordkraft restore campfire campfire-20261026T1840.tar.zst

# Eller start en ny container med dataene
nordkraft deploy ghcr.io/basecamp/once-campfire:latest --port 3000 \
  --persistence --volume-path /rails/storage \
  --volume-from campfire-20261026T1840.tar.zst
```

Filen er almindelig `tar` komprimeret med `zstd` og kan åbnes uden mine værktøjer:
`zstd -dc campfire-20261026T1840.tar.zst | tar -t`.

**Kun dataene følger med.** Arkivet indeholder volumen — ikke containerens miljøvariabler,
porte eller ressourcer. Starter du en ny container med `--volume-from`, skal du give de
samme `-e`/`--env-file` som den gamle havde (fx `SECRET_KEY_BASE` for en Rails-app), ellers
starter appen typisk ikke. Hent dem med `nordkraft init <container> --from-server` eller fra
din egen `.env`-fil, før du fjerner den gamle container.

**Konsistens.** Kører noden på LVM, tager jeg kopien fra et øjebliksbillede, så der ingen
nedetid er, og databaser kommer op som efter en strømafbrydelse (SQLite og PostgreSQL klarer
det). Ellers kopieres den kørende volume, og kommandoen siger `live` — stop containeren
først, hvis du vil være helt sikker på en konsistent kopi af en database.

**Gendannelse er sikker.** Arkivet pakkes ud ved siden af den eksisterende volume og
verificeres med sha256, før mapperne byttes. Fejler upload, checksum eller udpakning, er
volumen præcis som før. Containeren stoppes imens og startes igen bagefter.

Se [CLI reference](../reference/cli.md#backup) og [API reference](../reference/api.md#volume-backup-og-gendannelse).
