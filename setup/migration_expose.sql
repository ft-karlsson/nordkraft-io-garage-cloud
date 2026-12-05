-- Migration: public TCP ports ("expose"). See setup/EXPOSE.md.
--
-- An exposure makes ONE port of ONE container reachable from the internet for
-- protocols that are not HTTP(S): a database, a broker, a TLS endpoint with
-- the tenant's own certificate. Two modes:
--
--   port  one public port per exposure on the shared address (any TCP)
--   sni   one hostname per exposure on a shared port (TLS passthrough)
--
-- The row is the desired state. The edge objects (HAProxy frontend/backend,
-- firewall alias and rule) are derived from `id` and found by NAME, never by
-- a stored pfSense id, because those shift.
--
-- Idempotent. container-api applies it on every start (bootstrap.rs), and it
-- can be applied by hand:
--   psql -U garage_user -d garage_cloud -f migration_expose.sql

CREATE TABLE IF NOT EXISTS public.exposures (
    id              bigserial              PRIMARY KEY,
    user_id         character varying(36)  NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    -- Keyed by container NAME on purpose (same reasoning as tenant_peer_targets):
    -- an upgrade keeps the name, so the public address survives it.
    container_name  character varying(100) NOT NULL,
    target_port     integer                NOT NULL CHECK (target_port BETWEEN 1 AND 65535),
    mode            character varying(10)  NOT NULL CHECK (mode IN ('port', 'sni')),
    -- port mode: the public port on the shared address
    public_port     integer                UNIQUE,
    -- sni mode: the hostname clients present in the TLS ClientHello
    hostname        character varying(253) UNIQUE,
    -- Who may connect. Never empty unless is_public.
    allow_cidrs     text[]                 NOT NULL DEFAULT '{}',
    -- true = any source address. A separate, deliberate act (--public).
    is_public       boolean                NOT NULL DEFAULT false,
    -- NULL = no expiry; otherwise the reconciler closes it after this time
    expires_at      timestamp with time zone,
    -- pending   row written, edge objects not confirmed yet
    -- active    edge objects exist
    -- disabled  container is not running: reservation kept, port closed
    -- error     last attempt failed, the reconciler retries
    -- removing  being closed; the reconciler finishes it if a step failed
    status          character varying(20)  NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending', 'active', 'disabled', 'error', 'removing')),
    -- The container address the edge objects currently point at
    target_ip       character varying(45),
    last_error      text,
    -- VPN address of the peer that created it (audit)
    created_from    character varying(45),
    created_at      timestamp with time zone NOT NULL DEFAULT now(),
    updated_at      timestamp with time zone NOT NULL DEFAULT now(),
    UNIQUE (user_id, container_name, target_port),
    CONSTRAINT exposures_mode_fields CHECK (
        (mode = 'port' AND public_port IS NOT NULL AND hostname IS NULL)
        OR (mode = 'sni' AND hostname IS NOT NULL AND public_port IS NULL)
    ),
    CONSTRAINT exposures_never_open_by_accident CHECK (
        is_public OR cardinality(allow_cidrs) > 0
    )
);

CREATE INDEX IF NOT EXISTS idx_exposures_user ON public.exposures (user_id);
CREATE INDEX IF NOT EXISTS idx_exposures_container ON public.exposures (user_id, container_name);

-- How many exposures an account may have. Free within the limit.
ALTER TABLE public.plans ADD COLUMN IF NOT EXISTS max_public_ports integer NOT NULL DEFAULT 5;

-- IPv6 direct access gets the same source allowlist. Empty = any source
-- (what every rule created before this migration is).
ALTER TABLE public.ipv6_firewall_rules ADD COLUMN IF NOT EXISTS allow_cidrs text[] NOT NULL DEFAULT '{}';

-- `tcp.<base domain>` is the public name of exposures; never an ingress subdomain.
INSERT INTO public.reserved_subdomains (subdomain, reason)
SELECT 'tcp', 'public TCP ports (expose)'
WHERE NOT EXISTS (SELECT 1 FROM public.reserved_subdomains WHERE subdomain = 'tcp');
