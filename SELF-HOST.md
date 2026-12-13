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

Verify the archive with the checksum from your trusted release channel.
Use a new empty directory. Replace the filename and the hostname below.
Use lowercase and omit both the trailing slash and `:443`.

```bash
sha256sum runtap-linux-amd64.tar.gz
tar -xzf runtap-linux-amd64.tar.gz
sudo ./Runtap/runtap-host install https://runtap.example.com
```

The installer verifies and loads the image, saves the controls and configuration
under `/srv/runtap`, and starts both containers. You can delete the extracted
directory. Keep the original archive with your backups.

Check the public URL from another device. Expect HTTP 204. Certificate
issuance can take a minute.

```bash
curl -fsS -o /dev/null -w '%{http_code}\n' --retry 30 --retry-all-errors --retry-delay 2 --retry-max-time 120 https://runtap.example.com/ready
```

`/health` checks the HTTP process. `/ready` also requires the app runner to
have started and the scheduler to have read its queue recently. The scheduler
checks at least every 30 seconds when idle. These checks do not contact providers.
Test a connected account separately.

On the server, run `sudo /srv/runtap/runtap-host invite`. Open the one-use URL
privately and save the sign-in key in a password manager.

Choose **Install Ledger** under **Apps**. Open **Tools**, run `record` with
a message and check it with `list`. [Connect your agent](docs/mcp-connections.md)
to `https://runtap.example.com/mcp` and ask it to read the same entry.
Invite teammates from **Members & groups**. Each member can
[connect services](docs/integrations.md) for their own use.

## Operate

Run `sudo /srv/runtap/runtap-host status` to see the installed version, running
version, pending upgrade and container health. The data directory holds settings,
the vault key, databases, deployment files and TLS state.
To change configuration, edit `/srv/runtap/runtap.env` and run
`sudo /srv/runtap/runtap-host start`. See [company sign-in](docs/company-sso.md),
[provider OAuth](docs/provider-oauth.md) and [tracing](docs/tracing.md).

- **Unavailable site** — Run `sudo /srv/runtap/runtap-host status`. Use
  `sudo docker logs --tail 80 CONTAINER` with the displayed name.
  Check DNS and open ports for edge errors. If installation saved settings
  before failing to start, fix the problem and run `sudo /srv/runtap/runtap-host start`.
- **Lost operator key** — Run `sudo /srv/runtap/runtap-host reset`. This revokes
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
sudo /srv/runtap/runtap-host backup "$backup"
```

## Upgrade

Back up first. Verify and extract the new archive in a fresh directory.
Run the upgrade from the new release.

```bash
sudo ./Runtap/runtap-host upgrade
sudo /srv/runtap/runtap-host status
```

An interrupted upgrade leaves the installed command in place. If status
shows a pending version, run `sudo /srv/runtap/runtap-host upgrade` to
finish it. If Docker lost its image, run the upgrade from the matching
extracted archive. Runtap stops claiming work and interrupts unanswered forms during shutdown.
It allows up to 3 seconds for HTTP requests and 17 more for background work.
Docker allows 25 seconds before forcing a stop. Repeat the public readiness
check and read the earlier Ledger entry. Check Activity for interrupted work
before repeating any external action. To roll back, restore the pre-upgrade backup with its matching release.

## Restore on a fresh server

Prepare the server and extract the matching release as above. Skip
`install`. Copy a trusted backup to a private path on the server.
Restore leaves the services stopped.

```bash
sudo ./Runtap/runtap-host restore /var/backups/runtap/backup.tgz
```

Stop the old instance with `sudo /srv/runtap/runtap-host stop` before starting
the replacement so that scheduled work runs on only one server. Point the
original DNS name at the replacement and run `sudo /srv/runtap/runtap-host start`
there. Repeat the public health check. Sign in with an existing key, check
the schedule and run history, and read the Ledger entry from your agent.

For same-server recovery, choose a new directory. Set `RUNTAP_DATA` when you
run an extracted archive's installer, restore or upgrade command. The installed
command uses its own directory automatically.
Keep the original data until recovery is verified.

```bash
sudo env RUNTAP_DATA=/srv/recovered ./Runtap/runtap-host restore /var/backups/runtap/backup.tgz
sudo /srv/recovered/runtap-host start
```

## Remove

Back up first. Run `sudo /srv/runtap/runtap-host stop` to remove both containers.
This leaves the data directory and Docker images in place. After confirming
the backup, remove the private data and any images you no longer need. Retire the DNS record and close unused ports.
