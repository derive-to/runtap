-- Serialize first use across profiles. If an operator provisioned the schema,
-- the runtime role needs no CREATE privilege on the database.
SELECT pg_advisory_xact_lock(hashtextextended('runtap.schema.v1', 0));
DO $$
BEGIN
    IF to_regnamespace('runtap') IS NULL THEN
        CREATE SCHEMA runtap;
    END IF;
END $$;
CREATE TABLE IF NOT EXISTS runtap.profiles (
    id text PRIMARY KEY,
    version integer NOT NULL CHECK (version IN (1,2))
);
CREATE TABLE IF NOT EXISTS runtap.databases (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    profile text NOT NULL REFERENCES runtap.profiles(id),
    name text NOT NULL,
    stage text,
    bytes bigint NOT NULL DEFAULT 0 CHECK (bytes >= 0),
    UNIQUE (profile, name)
);
-- A new profile may share a database initialized by a previous release.
ALTER TABLE runtap.databases ADD COLUMN IF NOT EXISTS reporting text;
CREATE TABLE IF NOT EXISTS runtap.pages (
    database_id bigint NOT NULL REFERENCES runtap.databases(id) ON DELETE CASCADE,
    block bigint NOT NULL CHECK (block >= 0),
    data bytea NOT NULL CHECK (octet_length(data) = 4096),
    PRIMARY KEY (database_id, block)
);
-- Old binaries accept only version 1. Upgrade the constraint once so they
-- cannot mistake a migrated host for an empty SQLite database.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_attribute WHERE attrelid='runtap.databases'::regclass
                   AND attname='host_revision' AND NOT attisdropped) THEN
        ALTER TABLE runtap.databases ADD COLUMN host_revision bigint;
        ALTER TABLE runtap.profiles DROP CONSTRAINT profiles_version_check;
        ALTER TABLE runtap.profiles ADD CONSTRAINT profiles_version_check CHECK (version IN (1,2));
    END IF;
END $$;
CREATE TABLE IF NOT EXISTS runtap.config_migrations (
    version integer PRIMARY KEY CHECK (version > 0)
);
