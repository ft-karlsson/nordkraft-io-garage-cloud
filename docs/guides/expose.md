# Åbne porte (database, Kafka, egen TLS)

Dine containere er private. De kan nås over din VPN og ellers ikke. HTTPS-sider får en
offentlig adresse med [ingress eller dit eget domæne](domains.md). Denne guide handler om
resten: det, der **ikke er HTTP**. En database et eksternt system skal kunne nå, en
Kafka-broker, et TLS-endpoint hvor du selv holder certifikatet.

```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7
```

```
🔌 Opening a public port for pg:5432...
✅ Port is open

   Address: tcp.nordkraft.cloud:10042
   Target:  pg:5432
   Status:  Open.
   Allowed: 203.0.113.7/32
   TLS:     none added — bytes are forwarded as they are. Use TLS in your service.

   Your container sees connections coming from the platform's edge, not from the client's address.
   Change who may connect: nordkraft expose allow pg --add <address>
```

Den adresse virker fra `203.0.113.7` og ikke fra andre. Porten `10042` vælger platformen;
den følger containeren, så længe porten er åben.

!!! tip "Brug VPN'en, hvis du kan"
    Kan den anden ende komme på din VPN, så giv den en [peer](peers.md) i stedet. Det er
    stadig den bedste måde at nå en database på. `expose` er til de systemer, der ikke kan.

---

## Hvem må forbinde

En åben port **skal** have en liste over, hvem der må bruge den. Uden `--allow` siger
kommandoen nej.

```bash
# én adresse, flere adresser, et helt net
nordkraft expose add pg --port 5432 --allow 203.0.113.7
nordkraft expose add pg --port 5432 --allow 203.0.113.7,198.51.100.0/24
```

Alle andre afvises i platformens firewall. De når hverken din container eller dens
login-prompt.

Din egen offentlige adresse finder du med `curl -4 ifconfig.me`. Private adresser som
`192.168.x.x` og `10.x.x.x` afvises: de findes kun bag din egen router og kan aldrig komme
udefra.

Listen kan rettes, mens porten er åben, uden at igangværende forbindelser ryger:

```bash
nordkraft expose allow pg --add 192.0.2.44
nordkraft expose allow pg --rm 203.0.113.7
nordkraft expose allow pg --set 192.0.2.44,198.51.100.0/24
```

```
✅ Updated

   Address: tcp.nordkraft.cloud:10042
   Target:  pg:5432
   Status:  Open.
   Allowed: 192.0.2.44/32, 198.51.100.0/24
   TLS:     none added — bytes are forwarded as they are. Use TLS in your service.
```

### Åben for alle

```bash
nordkraft expose add web-tls --port 8443 --sni --public
```

`--public` åbner porten for hele internettet, og du bliver bedt om at bekræfte. Nye porte
bliver fundet af scannere inden for timer, og de prøver standardkodeord. Platformen kan ikke
se, om din tjeneste kræver login. Brug det kun til noget, der er bygget til at stå på
internettet.

```
🔌 Opening a public port for cache:6379...

   ⚠ --public opens this port to EVERY address on the internet. Scanners find new ports within
     hours and will try default and weak passwords. The platform cannot check that your service
     authenticates its clients.
   ⚠ Redis has no authentication by default. Set `requirepass` (or ACLs) before exposing it.

Open it anyway? [y/N]
```

I et script eller uden terminal stopper kommandoen her og beder dig gentage med `-y`. Svaret
viser bagefter `Allowed: EVERY address (public)`. Tilbage til en liste:
`nordkraft expose allow cache --set 203.0.113.7`.

### Luk igen af sig selv

```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7 --ttl 24h
```

Godt til "min kollega skal lige ind i dag". Porten lukkes, når tiden er gået.

---

## To tilstande

| | Port-tilstand (standard) | SNI-tilstand (`--sni`) |
|---|---|---|
| Virker med | al TCP | forbindelser, der starter med TLS |
| Adresse | `tcp.nordkraft.cloud:10042` | `mit-navn.tcp.nordkraft.cloud:8443` |
| Kryptering | det din tjeneste selv gør | TLS hele vejen; du holder certifikatet |
| Kan platformen læse trafikken | ja, hvis du sender klartekst | nej |

**Port-tilstand** sender bytes videre, som de er. Den lægger ingen kryptering på. Slå TLS til
i din tjeneste.

**SNI-tilstand** deler én port mellem alle og sender forbindelsen videre ud fra det hostname,
klienten beder om i TLS-håndtrykket. Certifikat og nøgle ligger i din container.

```bash
nordkraft expose add kafka-0 --port 9093 --sni --name kafka-0 --allow 198.51.100.0/24
```

```
🔌 Opening a public port for kafka-0:9093...
✅ Port is open

   Address: kafka-0.tcp.nordkraft.cloud:8443
   Target:  kafka-0:9093
   Status:  Open.
   Allowed: 198.51.100.0/24
   TLS:     TLS passthrough, routed by hostname (SNI). Your container holds the certificate.
```

Alle SNI-porte deler `8443`; det er navnet, der skiller dem. En klient, der beder om et andet
navn eller slet ikke sender SNI, bliver afbrudt.

Certifikatet skal passe til navnet. For `*.tcp.nordkraft.cloud`-navne betyder det dit eget CA,
som klienterne stoler på. Vil du have et offentligt certifikat, så brug dit eget hostname:

```bash
nordkraft expose add kafka-0 --port 9093 --sni --hostname kafka.mitfirma.dk --allow 198.51.100.0/24
```

Første gang svarer kommandoen med to DNS-records (en TXT som bevis og en A/CNAME). Opret dem
hos din DNS-udbyder, vent til de er slået igennem, og kør kommandoen igen.

---

## PostgreSQL

Brug port-tilstand. Den virker med alle klienter.

```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7
psql "host=tcp.nordkraft.cloud port=10042 dbname=app user=app sslmode=require"
```

- Kræv TLS og stærke kodeord i databasen: `hostssl all all all scram-sha-256` i `pg_hba.conf`.
- Din database ser forbindelsen komme fra platformens kant, ikke fra klientens adresse. Du kan
  derfor ikke styre adgang på IP i `pg_hba.conf`. Det gør allowlisten.
- SNI-tilstand kræver PostgreSQL 17 i begge ender og `sslnegotiation=direct` hos klienten.
  Ældre klienter starter i klartekst og kan ikke rutes på hostname.

## Kafka

En Kafka-klient får brokerens adresse at vide af brokeren selv (`advertised.listeners`) og
forbinder så dertil. Den offentlige adresse skal derfor stå i brokerens konfiguration.

```bash
# 1. åbn porten og se adressen
nordkraft expose add kafka-0 --port 9093 --allow 198.51.100.0/24

# 2. fortæl brokeren, hvad den hedder udefra
nordkraft spec-set kafka-0 env.KAFKA_ADVERTISED_LISTENERS \
  "INTERNAL://kafka-0:9092,EXTERNAL://tcp.nordkraft.cloud:10057"
nordkraft upgrade kafka-0
```

- Adressen følger containerens navn og overlever `upgrade`.
- Én `expose` per broker. Med flere brokere er SNI-tilstand pænest: ét navn per broker på
  samme port.
- Den eksterne listener skal være `SASL_SSL` eller mTLS. En `PLAINTEXT`-listener på
  internettet er en åben broker, og `expose` advarer, hvis du åbner port 9092.

## Tjenester uden login

Redis, MongoDB, Elasticsearch/OpenSearch, memcached og etcd kører uden login, som de kommer.
`expose` kender deres standardporte og beder dig bekræfte. Slå adgangskontrol til først.

---

## Se og luk

```bash
nordkraft expose ls            # alle dine åbne porte
nordkraft expose show pg       # detaljer for én container
nordkraft expose rm pg         # luk (alle containerens porte)
nordkraft expose rm pg --port 5432
```

```
$ nordkraft expose ls
🔌 Public ports:

   kafka-0.tcp.nordkraft.cloud:8443  →  kafka-0:9093   Open.
      allowed: 198.51.100.0/24
   tcp.nordkraft.cloud:10042  →  pg:5432   Open.
      allowed: 192.0.2.44/32, 198.51.100.0/24

   2 of 5 used

$ nordkraft expose rm pg
✅ Closed
   tcp.nordkraft.cloud:10042
```

Alle kommandoer tager `--json`, når et script skal læse svaret.

`nordkraft events` viser, hvornår en port blev åbnet, ændret og lukket.

## Godt at vide

- **Stopper du containeren**, lukkes porten inden for et minut. Adressen er reserveret og er
  den samme, når containeren starter igen.
- **Fjerner du containeren**, lukkes dens porte.
- Op til **5 åbne porte** er med i planen. De koster ikke ekstra.
- Hele platformen deler én internetforbindelse. Et angreb mod en `--public` port rammer derfor
  også andre. Med en allowlist bliver trafikken smidt væk i firewallen.
- Portene er IPv4. Til IPv6 har en container sin egen adresse:
  `nordkraft ipv6 open <navn> --allow <IPv6-adresse>`.
- Kun TCP. UDP er ikke med endnu.
