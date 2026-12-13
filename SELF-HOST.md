# Self-host one Runtap instance

Use a native Linux ARM64 or AMD64 host with Docker Engine, Docker Compose,
and a local Linux filesystem. The host command needs Bash, GNU coreutils,
GNU tar, gzip, `flock`, and OpenSSL. Point a DNS record at the host and allow
TCP ports 80 and 443. Caddy serves the dashboard at `/` and MCP at `/mcp` on
the same HTTPS origin. Run the commands from the matching Runtap source checkout.

## Prepare the host

The runner needs unprivileged user namespaces. On an AppArmor host, install
the Runtap profile before starting the deployment.

```bash
sudo install -m 0644 deploy/self-host/runner/apparmor /etc/apparmor.d/runtap-container
```

For Debian 12 with AppArmor 3, install the profile with `sed`.

```bash
sed 's/<abi\/4\.0>/<abi\/3.0>/; /^[[:space:]]*userns,$/d' deploy/self-host/runner/apparmor |
  sudo tee /etc/apparmor.d/runtap-container >/dev/null
```

Load the installed profile.

```bash
sudo apparmor_parser -r -T /etc/apparmor.d/runtap-container
```

## Start the instance

Choose the HTTPS origin and the image tag. Use a lowercase hostname and omit
`:443` for the default port. The first command creates `/srv/runtap`, including
the vault key and private settings file.

```bash
sudo deploy/self-host/runtap-host init https://runtap.example.com runtap:0.1.0
```

Use `sudo docker load --input /path/to/verified-image.tar.gz` to load a
verified release image with the selected tag. To build the image from the
checkout, run this command.

```bash
sudo deploy/self-host/runtap-host build
```

To build the same tag with a verified independent catalog archive instead,
run the following from the source root. The directory must be new. Use the
tag you chose at initialization. The standalone build needs no catalog files.

```bash
mkdir catalog-release
tar -xzf /path/to/verified-catalog.tar.gz -C catalog-release
chmod -R a+rX catalog-release
sudo docker build --target with-catalog -f deploy/self-host/Dockerfile -t runtap:0.1.0 .
```

Start the instance, wait for the HTTPS health check, and create the invite.

```bash
sudo deploy/self-host/runtap-host start
curl --fail --retry 30 --retry-connrefused --retry-max-time 120 https://runtap.example.com/health
sudo deploy/self-host/runtap-host invite
```

Open the one-use enrollment URL and save the sign-in key. Choose **Install
Ledger** in **Apps** to try a tool without a provider account. Open the app's
**Tools** and call `record` with a message, then call `list` to read it back.
To call the app from an MCP client, create an agent connection. [Agent connections](docs/mcp-connections.md)

Invite members from **Members & groups**. Members connect their provider
accounts under **Accounts**. [Provider OAuth](docs/provider-oauth.md) · [Company SSO](docs/company-sso.md)

Configure the instance in `/srv/runtap/runtap.env`. Run `runtap-host start`
again after editing the file. Set `RUNTAP_CATALOG_URL` to the public HTTPS
index URL of a supplemental catalog. To use a release image packaged with
a catalog, choose its image tag during `init` or `redeploy`.

## Back up the instance

Save the backup in a private directory outside `/srv/runtap`. The instance
stays offline while the command copies the profile, vault key, TLS state,
and `runtap.env`. The command resumes services that were running before the backup.
Store the archive securely since it contains the key and private state. Keep
a verified copy of the exact Runtap image and matching checkout with the backup.

```bash
sudo install -d -m 0700 /var/backups/runtap
backup="/var/backups/runtap/runtap-$(date -u +%Y%m%dT%H%M%SZ).tgz"
sudo deploy/self-host/runtap-host backup "$backup"
```

## Restore and verify a backup

Restore a trusted archive into a new directory. The old deployment remains
available on disk for recovery. Stop it before serving the restored instance
at the same HTTPS origin. Run the restore using the checkout and image that
match the backup. When replacing a host, prepare AppArmor on the replacement
host if needed and run the `stop` command on the old host. Point the original
DNS name at the replacement host when you are ready to start.

```bash
sudo env RUNTAP_DATA=/srv/runtap-restored deploy/self-host/runtap-host restore "$backup"
sudo deploy/self-host/runtap-host stop
sudo env RUNTAP_DATA=/srv/runtap-restored deploy/self-host/runtap-host start
curl --fail --retry 30 --retry-connrefused --retry-max-time 120 https://runtap.example.com/health
```

Sign in with an existing key and open a previously deployed app. Use an existing
MCP connection to call a tool and check the restored app data and job history.
Keep using `RUNTAP_DATA=/srv/runtap-restored` for commands against this instance.

## Redeploy the daemon

Back up the instance before a release change. Check out the matching release,
verify and load its image, then redeploy. The command records the new tag in
`runtap.env` and replaces the daemon. If you need to return to the previous
release after it has started, restore the pre-upgrade backup and use the
matching image.

```bash
sudo deploy/self-host/runtap-host redeploy runtap:0.2.0
curl --fail --retry 30 --retry-connrefused --retry-max-time 120 https://runtap.example.com/health
```

Use **Your profile** to review browser sessions or replace your sign-in key.
If you lose the operator key, run `sudo deploy/self-host/runtap-host reset`
and use the new enrollment URL. The reset revokes the operator's previous
access.

Set `RUNTAP_RELEASE_FEED` in `runtap.env` to a trusted public HTTPS JSON file
to enable update notices. The file can include `latest` and `beta` entries
with semantic versions and optional same-origin release notes. The feed
supplies version information. Set `RUNTAP_NO_UPDATE_CHECK=1` to disable the
check. Run `runtap-host start` after changing either setting.

```json
{
  "latest": { "version": "0.2.0", "notes": "/releases/0.2.0" },
  "beta": { "version": "0.3.0-beta.1" }
}
```

## Verify the deployment

Run the proof from the repository root with Python 3 and a native Docker
Engine. The proof uses a disposable deployment on loopback. It enrolls an
operator over HTTPS, calls Ledger through scoped MCP OAuth, redeploys the
image, and restores the profile to a fresh directory. It checks the recovered
session, grant, scheduled run, and app data. Set `RUNTAP_TEST_APPARMOR=1` on an
AppArmor host to check the enforced profile.

```bash
sudo env RUNTAP_TEST_HTTP_PORT=18080 RUNTAP_TEST_HTTPS_PORT=18443 python3 deploy/self-host/prove.py
```

To use a loaded release image, pass `RUNTAP_TEST_SKIP_BUILD=1` and
`RUNTAP_TEST_IMAGE=<tag>` to `env`. From a client outside the deployment host,
verify sign-in, MCP discovery and invocation, account links, permissions, and
a scheduled run across a restart. Run the isolation proof on the target Docker
host. [Linux runner proof](deploy/self-host/runner/README.md)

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
  With the deployment helper, use `deploy/self-host/runtap-host migrate-postgres`
  after stopping the old host and building the new image.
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
