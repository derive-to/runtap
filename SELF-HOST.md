# Self-host Runtap on Linux

Run one instance for your devices or team. The dashboard and agent connections
share an HTTPS address. The Linux archive includes the daemon, dashboard,
app runner, catalog and deployment tools. On first start Docker pulls the
pinned Caddy image from Docker Hub and Caddy obtains a certificate.

## Prepare a server

- Use a Linux server matching the release architecture with a local filesystem,
  [Docker Engine 25+ and Compose 2.20.2+](https://docs.docker.com/engine/install/) in the
  default rootful context, and unprivileged user namespaces. Enable Docker at boot.
- The host tools use Bash, GNU coreutils, GNU tar, gzip, sed, grep, flock
  and OpenSSL. If Docker uses AppArmor, install the `apparmor` package.
  Runtap loads its profile automatically.
- Point a DNS A record at the server. Allow inbound TCP ports 80 and 443.
  Remove any AAAA record unless IPv6 reaches this service too. Allow outbound
  HTTPS for Docker Hub, certificate issuance and the services you connect.

## Install

Verify the archive against the checksum from your release channel. On the
server, substitute your archive path and hostname below. Use lowercase,
without a trailing slash or `:443`. Keep the extracted directory in place.
Docker mounts the Caddy configuration from it.

```bash
sudo mkdir /opt/runtap-1
sudo tar -xzf runtap-linux-amd64.tar.gz -C /opt/runtap-1
cd /opt/runtap-1/Runtap
sudo ./runtap-host install https://runtap.example.com
sudo ./runtap-host status
```

Check the public URL from another device. Expect HTTP 204. Certificate
issuance can take a minute.

```bash
curl -fsS -o /dev/null -w '%{http_code}\n' --retry 30 --retry-all-errors --retry-delay 2 --retry-max-time 120 https://runtap.example.com/health
```

On the server, run `sudo ./runtap-host invite`. Open the one-use URL
privately and save the sign-in key in a password manager.

Choose **Install Ledger** under **Apps**. Open **Tools**, run `record` with
a message and check it with `list`. [Connect your agent](docs/mcp-connections.md)
to `https://runtap.example.com/mcp` and ask it to read the same entry.
Invite teammates from **Members & groups**. Each member can
[connect services](docs/integrations.md) for their own use.

## Operate

Run commands from the installed release directory. The private directory
`/srv/runtap` contains settings, the vault key, the database and TLS state.
To change configuration, edit `/srv/runtap/runtap.env` and run
`sudo ./runtap-host start`. See [company sign-in](docs/company-sso.md),
[provider OAuth](docs/provider-oauth.md) and [tracing](docs/tracing.md).

- **Unavailable site** — Run `sudo ./runtap-host status`. Use
  `sudo docker logs --tail 80 CONTAINER` with the displayed name.
  Check DNS and open ports for edge errors. If installation saved settings
  before failing to start, fix the problem and run `sudo ./runtap-host start`.
- **Lost operator key** — Run `sudo ./runtap-host reset`. This revokes
  the operator's previous access and prints a fresh enrollment URL.
- **Custom catalog** — Set `RUNTAP_CATALOG_URL` to a trusted public
  HTTPS index to replace the bundled feed in default discovery. Unset it
  to return to the official catalog.
- **Update notices** — Set `RUNTAP_RELEASE_FEED` to a trusted public HTTPS
  JSON URL serving a document such as
  `{"latest":{"version":"0.2.0","notes":"/releases/0.2.0"}}`.
  Release notes are optional and must share the feed's origin.
  The feed can also include a `beta` entry. Set `RUNTAP_NO_UPDATE_CHECK=1`
  to disable checks.

## Back up

Choose a new file outside the data directory. Runtap stops both services
during the copy and resumes those that were running. The archive contains
private data and keys. Store it encrypted off the server together with
the exact release archive used to run this instance.

```bash
sudo install -d -m 0700 /var/backups/runtap
backup="/var/backups/runtap/runtap-$(date -u +%Y%m%dT%H%M%SZ).tgz"
sudo ./runtap-host backup "$backup"
```

## Upgrade

Back up first. Extract the verified new release into a separate directory.
Run the upgrade there and use that directory for subsequent commands.

```bash
sudo mkdir /opt/runtap-2
sudo tar -xzf /path/to/new/runtap-linux-amd64.tar.gz -C /opt/runtap-2
cd /opt/runtap-2/Runtap
sudo ./runtap-host upgrade
sudo ./runtap-host status
```

Repeat the public health check, sign in and read the earlier Ledger entry.
If the upgrade is interrupted, rerun it from the new directory before
backing up again. To roll back, restore the pre-upgrade backup with its matching release.

## Restore on a fresh server

Prepare the server and extract the matching release as above. Skip
`install`. Copy a trusted backup to a private path on the server.
Restore leaves the services stopped.

```bash
cd /opt/runtap-1/Runtap
sudo ./runtap-host restore /var/backups/runtap/backup.tgz
```

Stop the old instance with `sudo ./runtap-host stop` before starting
the replacement so that scheduled work runs on only one server. Point the
original DNS name at the replacement and run `sudo ./runtap-host start`
there. Repeat the public health check. Sign in with an existing key, check
the schedule and run history, and read the Ledger entry from your agent.

For same-server recovery, use a new data directory. Prefix the restore,
start and all subsequent commands with `sudo env RUNTAP_DATA=/srv/runtap-restored`
in place of `sudo`. Keep the original data until recovery is verified.

## Remove

Back up first. Run `sudo ./runtap-host stop` to remove both containers.
This leaves the data, release directory and Docker images in place.
After confirming the backup, remove the release directory and any private
data you no longer need. Retire the DNS record and close unused ports.

## Postgres storage

Use one Postgres database for Runtap and the workspace if desired.
Set `RUNTAP_DATABASE_URL` in the private server environment or the self-hosted
`runtap.env` file. Use a direct Postgres URL with `sslmode=require`.
Use `sslmode=disable` only for an isolated local database.
Keep the URL out of app settings, browser code and logs.
The host uses up to 12 connections per process.

Use a separate database role with permission to create and own the `runtap`
schema. An operator can pre-create that schema for the role. Runtap uses
schema-qualified tables. It does not need access to Derive's tables.
Use one daemon per profile. Keep the profile and vault volumes.

- For a new profile, start normally. The host initializes Postgres on first use.
- For an existing SQLite profile, stop the host and back up the profile and vault.
  Set the URL. Run `runtap migrate-postgres` with the same profile, then start the host.
  With the deployment helper, run `sudo ./runtap-host migrate-postgres`
  after stopping the host and selecting an image with Postgres support.
- Allow enough local space for a temporary database copy. Migration checks each
  copy and imports the databases in one transaction. Rerunning after success
  verifies the binding. Keep the original SQLite files as a pre-migration backup.
  They receive no further changes. Never switch back by deleting the marker.
- Verify with `runtap diagnostics health`. Confirm the app inventory after restart.

The `postgres-profile` file identifies the matching Postgres profile. A missing
URL or unmatched database stops startup. When taking a backup, stop the service.
Save the database, profile, settings and vault together. The local archive alone
cannot restore a Postgres profile. Restore matching copies before starting.
To roll back to SQLite, restore the complete pre-migration backup.
Changes made after that backup will not be present.

### Integration configuration

With Postgres selected, Runtap stores the host configuration in native tables.
The host upgrades an existing Postgres profile during startup. Before the first
upgrade, stop the old host and back up the database, profile and vault together.
Allow the Runtap role to create and alter tables in its schema. The upgrade
compares every imported host row with a fresh read before removing the old
host pages. A failed transaction leaves the previous host data in place.

Check the profile version and count the remaining host pages with this query.

```sql
SELECT p.version, d.host_revision, count(b.block) AS host_pages
FROM runtap.profiles p
JOIN runtap.databases d ON d.profile = p.id AND d.name = 'host.sqlite'
LEFT JOIN runtap.pages b ON b.database_id = d.id
GROUP BY p.id, p.version, d.host_revision;
```

For every upgraded profile, expect version 2, a positive revision and zero
host pages. Other profiles upgrade when their hosts start. A prior binary
cannot open version 2. To roll back, restore the matching pre-upgrade backup.

Use Runtap for all configuration writes. Its access engine maintains an
in-memory working copy and checks the revision on each transaction. Direct SQL
writes can leave this copy stale. Keep host tables private. They include
account details, grant hashes and encrypted secrets. Keep the vault key
outside Postgres. Losing that key prevents decryption.

The app databases and the job, event and activity stores still use SQLite pages.
Access app records through Runtap.
Use the optional reporting tables below for direct SQL joins.
Use a nearby database. Large writes use memory for dirty pages and rollback data.

### Reporting tables

A profile operator can expose selected app tables to trusted SQL readers.
This publishes every row and column in those tables. Direct database access
does not apply Runtap grants or workspace permissions. Use a separate reader
role. Give it schema usage and SELECT on only the approved tables or restricted
views. Keep the writer role and raw page tables private. Review default grants
before publishing. Do not give agents database credentials.

Stop the host. Keep the same profile and Postgres settings. For an app called
`pipeline` with two related tables, run these commands.

```sh
runtap tables pipeline accounts opportunities
runtap tables pipeline
```

The first command creates and fills the tables. The second lists their names.
Start the host again. Use the returned names in queries. Replace 53 below with
the actual database ID. Different profiles and app copies have different IDs.

```sql
SELECT a.name, sum(o.amount_cents) AS open_cents
FROM runtap.r_53_accounts a
JOIN runtap.r_53_opportunities o ON o.account_id = a.id
WHERE o.stage = 'open'
GROUP BY a.id, a.name;
```

Write through the app. Treat the Postgres tables as read-only. Each commit reads
the app database and compares the selected rows. Postgres applies inserts,
updates and deletes in the same transaction as the app data. Use this feature
for small datasets. A type mismatch, schema change or limit violation blocks
the app commit. The host reports a storage error to the caller.

- Use up to 16 ordinary tables with up to 64 columns each. Use lowercase ASCII
  names starting with a letter, followed by letters, digits or underscores.
  Keep names within 40 characters. Internal tables and views are excluded.
- Use INTEGER or INT, finite REAL and UTF-8 TEXT without NUL. Each table needs
  one non-null primary key column. Reference an explicit parent primary key.
  Include each parent table. The adapter copies nullability and keys.
  Other indexes, defaults and checks stay in the app.
- Keep the whole app file within 16 MiB, including app metadata. Keep the selected
  tables within 25,000 rows combined and 16 MiB of JSON per table.

Before a schema change or a downgrade, stop the host and remove dependent
views. Run `runtap tables pipeline --clear`. This drops only the reporting
tables for this app. The app keeps its records. After migration, publish
again and restore reader grants. Older hosts cannot refresh these tables.
