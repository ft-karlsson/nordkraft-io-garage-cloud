# Netværk

!!! info "Kommer snart"
    Denne guide er under udarbejdelse.

## Netværksoversigt

```
Internet
    │
    ├── IPv4: ingress via HAProxy (*.nordkraft.cloud)
    │         åbne TCP-porte (tcp.nordkraft.cloud:10000-10999), kun for din allowlist
    │
    └── IPv6: direkte adgang (2a05:f6c3:444e::/64)

WireGuard VPN (172.20.0.0/16)
    │
    └── 172.20.0.254 → API Server (controller)
            │
            └── 172.21.x.0/24 → Dine containere
```

## IP-allokering

Hver bruger får:

- **VPN IP:** 172.20.1.x (din identitet)
- **Container subnet:** 172.21.x.0/24 (dine containere)
- **IPv6 range:** Adresser fra vores /64 prefix

## Adgang til containere

### Via VPN (privat)
```bash
curl http://172.21.5.15
```

### Via HTTPS (offentlig)
```bash
nordkraft ingress enable myapp --subdomain test
# https://test.nordkraft.cloud
```

### Via en åben TCP-port (offentlig, til det der ikke er HTTP)
```bash
nordkraft expose add pg --port 5432 --allow 203.0.113.7
# tcp.nordkraft.cloud:10042, kun for den adresse
```
Se [Åbne porte](../guides/expose.md).

### Via IPv6 (offentlig)
```bash
nordkraft ipv6 open myapp --allow 2001:db8:1234::/48
# http://[2a05:f6c3:444e::xxxx]/, kun for de adresser

nordkraft ipv6 open myapp --public
# for alle
```
