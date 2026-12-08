-- Monitoring Foundation: what every node and container is doing. See
-- setup/MONITORING.md. Idempotent; the controller applies it on every
-- start, or by hand:
--   sudo -u postgres psql garage_cloud -f setup/migration_monitoring.sql

-- One row per container per minute, from the agent's telemetry message.
-- Counters (cpu_usec, rx/tx_bytes, host_cpu_usec) are the delta over the
-- interval; gauges (mem_bytes, pids) are the value at the end of it. A
-- stopped container has a row with its state and NULL counters: it still
-- existed that minute. Pruned after 7 days; the hourly table keeps the
-- history. Goes with the customer when the account is purged.
CREATE TABLE IF NOT EXISTS public.container_samples_minute (
    container_id character varying(64) NOT NULL,
    ts timestamp with time zone NOT NULL,
    user_id character varying(36) NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    node_id character varying(50) NOT NULL,
    container_name character varying(100) NOT NULL,
    state character varying(20) NOT NULL,
    interval_s double precision NOT NULL,
    cpu_usec bigint,
    mem_bytes bigint,
    mem_limit_bytes bigint,
    pids integer,
    rx_bytes bigint,
    tx_bytes bigint,
    host_mem_bytes bigint,
    host_cpu_usec bigint,
    PRIMARY KEY (container_id, ts)
);
CREATE INDEX IF NOT EXISTS container_samples_minute_user_ts_idx
    ON public.container_samples_minute (user_id, ts);
CREATE INDEX IF NOT EXISTS container_samples_minute_ts_idx
    ON public.container_samples_minute (ts);

-- Hourly rollup of the minute rows: the long-term record and the metering
-- input. running_minutes counts the minute rows whose state was running.
-- The *_alloc columns are copied from `containers` at rollup time, so the
-- row carries the allocation that was in force, not the current one.
CREATE TABLE IF NOT EXISTS public.container_samples_hourly (
    container_id character varying(64) NOT NULL,
    hour timestamp with time zone NOT NULL,
    user_id character varying(36) NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    node_id character varying(50) NOT NULL,
    container_name character varying(100) NOT NULL,
    samples integer NOT NULL,
    running_minutes integer NOT NULL,
    cpu_usec bigint NOT NULL,
    cpu_avg_cores double precision,
    mem_avg_bytes double precision,
    mem_max_bytes bigint,
    mem_limit_bytes bigint,
    pids_max integer,
    rx_bytes bigint NOT NULL,
    tx_bytes bigint NOT NULL,
    host_mem_avg_bytes double precision,
    host_cpu_usec bigint NOT NULL,
    vcpu_alloc double precision,
    mem_alloc_mb bigint,
    volume_alloc_mb bigint,
    PRIMARY KEY (container_id, hour)
);
CREATE INDEX IF NOT EXISTS container_samples_hourly_user_hour_idx
    ON public.container_samples_hourly (user_id, hour);

-- The latest heartbeat of each minute, per node. Not a customer's: kept
-- for 7 days, then the hourly table.
CREATE TABLE IF NOT EXISTS public.node_samples_minute (
    node_id character varying(50) NOT NULL,
    ts timestamp with time zone NOT NULL,
    load_1 double precision,
    load_5 double precision,
    load_15 double precision,
    mem_total_mb bigint,
    mem_available_mb bigint,
    disk_total_mb bigint,
    disk_free_mb bigint,
    rootfs_total_mb bigint,
    rootfs_free_mb bigint,
    uplink_rx_bytes bigint,
    uplink_tx_bytes bigint,
    containers_running integer,
    containers_total integer,
    agent_version character varying(32),
    containerd_ok boolean,
    PRIMARY KEY (node_id, ts)
);

CREATE TABLE IF NOT EXISTS public.node_samples_hourly (
    node_id character varying(50) NOT NULL,
    hour timestamp with time zone NOT NULL,
    samples integer NOT NULL,
    load_1_avg double precision,
    load_1_max double precision,
    mem_available_min_mb bigint,
    disk_free_min_mb bigint,
    rootfs_free_min_mb bigint,
    uplink_rx_bytes bigint,
    uplink_tx_bytes bigint,
    containers_running_avg double precision,
    PRIMARY KEY (node_id, hour)
);

-- One row per observed state transition, from diffing the heartbeat's
-- container snapshot against the last known state. A row with
-- from_state NULL is the first time the controller saw the container. A
-- running → running row is a task restart (new pid): that is what a crash
-- loop looks like. Kept forever.
CREATE TABLE IF NOT EXISTS public.container_state_changes (
    id bigserial PRIMARY KEY,
    container_id character varying(64) NOT NULL,
    user_id character varying(36) REFERENCES public.users(id) ON DELETE CASCADE,
    node_id character varying(50) NOT NULL,
    container_name character varying(100) NOT NULL,
    ts timestamp with time zone NOT NULL,
    from_state character varying(20),
    to_state character varying(20) NOT NULL,
    exit_code integer,
    pid integer
);
CREATE INDEX IF NOT EXISTS container_state_changes_container_ts_idx
    ON public.container_state_changes (container_id, ts DESC);
CREATE INDEX IF NOT EXISTS container_state_changes_ts_idx
    ON public.container_state_changes (ts);

-- One row per alarm, closed in place. At most one open row per (kind,
-- subject); `subject` is a node id or a container id. `details` is the
-- text that went to the owner: numbers and ids, never a customer's name.
CREATE TABLE IF NOT EXISTS public.alarms (
    id bigserial PRIMARY KEY,
    kind character varying(40) NOT NULL,
    subject character varying(64) NOT NULL,
    node_id character varying(50),
    user_id character varying(36) REFERENCES public.users(id) ON DELETE CASCADE,
    opened_at timestamp with time zone NOT NULL DEFAULT now(),
    closed_at timestamp with time zone,
    details text
);
CREATE UNIQUE INDEX IF NOT EXISTS alarms_open_unique_idx
    ON public.alarms (kind, subject) WHERE closed_at IS NULL;
CREATE INDEX IF NOT EXISTS alarms_opened_idx ON public.alarms (opened_at DESC);
