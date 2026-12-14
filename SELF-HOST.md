# Self-host Runtap on Linux

Run one instance for your devices or team. The dashboard and agent connections
share an HTTPS address. The Linux archive includes the daemon, dashboard,
app runner, catalog and deployment tools. On first start Docker pulls the
pinned Caddy image from Docker Hub and Caddy obtains a certificate.

## Prepare a server

- Use a Linux server matching the release architecture with a local filesystem,
  [Docker Engine 25+, Docker CLI and Compose 2.20.2+](https://docs.docker.com/engine/install/) in the
  default rootful context, and unprivileged user namespaces. Enable Docker at boot.
- The host tools use Bash, GNU coreutils, GNU tar, gzip, sed, grep, flock
  and OpenSSL. If Docker uses AppArmor, install the `apparmor` package.
  Runtap loads its profile automatically.
- Point a DNS A record at the server. Allow inbound TCP ports 80 and 443.
  Remove any AAAA record unless IPv6 reaches this service too. Allow outbound
  HTTPS for Docker Hub, certificate issuance and the services you connect.

## Verify and extract a release

Use a fresh folder containing just the Linux archive for this server.

```bash
sha256sum runtap-linux-*.tar.gz
```

Compare the entire checksum with the one from your trusted release channel.
If it matches, extract the archive and check that the version ends with the
12-character commit from the filename.

```bash
tar -xzf runtap-linux-*.tar.gz
cat Runtap/VERSION
```

## Install

For a new instance, replace the example hostname with yours. Use lowercase
and omit the trailing slash and `:443`. For an existing instance, [upgrade](#upgrade).

```bash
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
Test a connected account separately. During [restore review](#review-restored-work),
`/ready` returns 503 and Docker checks `/health`.

On the server, run `sudo /srv/runtap/runtap-host invite`. Open the one-use URL
privately and save the sign-in key in a password manager.

Choose **Install Ledger** under **Apps**. Open **Tools**, run `record` with
a message and check it with `list`. [Connect your agent](docs/mcp-connections.md)
to `https://runtap.example.com/mcp` and ask it to read the same entry.

Members choose a client in **Connections → Agents** and sign in with their
own Runtap accounts. Keep `/.well-known/`, `/oauth/` and `/mcp` on the same
HTTPS origin. Clients that publish their registration details need Runtap
to fetch that public HTTPS document. Cloud clients such as ChatGPT and
Claude Chat also need to reach your server from their own network.

## Share your workspace

Each installation is one workspace. If you use it alone, you’re ready.
To give teammates a recognizable name and icon, open **Workspace → General**.
Renaming changes the suggested [agent connection name](docs/mcp-connections.md).
It leaves the address and existing connections alone.

1. In **Workspace → Members**, create an invitation. Share the link privately.
2. In **Groups**, create a group and choose a member. Review their access before adding them.
3. Share an app from its **Access** tab or offer an
   [integration setup](docs/provider-oauth.md) to the group. Each member
   [connects their own account](docs/integrations.md).

Select a group to review the apps and integration setups you manage.
Choose **Remove** next to a member to see what they’ll lose or keep before
you confirm. Select an app to change this group’s role. Before you reduce
access, you’ll see who can still run or edit the app and why. Other owners’
private grants stay hidden. Removing someone from a group leaves their
personal accounts intact.

**Cancel invitation** invalidates the sign-in link. **Renew invitation**
issues a new link for the same person. To remove someone permanently,
choose **Revoke** and review the impact on their shared accounts and work.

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

Choose a new file outside the data directory. Leave settings and files
unchanged until the command finishes. Runtap stops both services during
the copy and resumes those that were running. The archive contains
private data and keys. Store it encrypted off the server together with
the exact release archive used to run this instance.

```bash
sudo install -d -m 0700 /var/backups/runtap
backup="/var/backups/runtap/runtap-$(date -u +%Y%m%dT%H%M%SZ).tgz"
sudo /srv/runtap/runtap-host backup "$backup"
```

### Move to another server

For a planned move, stop the source **before** the final backup. Keep it
stopped. This prevents the source from running any of the work in that backup.

```bash
sudo /srv/runtap/runtap-host stop
sudo /srv/runtap/runtap-host backup /var/backups/runtap/migration.tgz
```

[Restore](#restore-on-a-fresh-server) that archive on the replacement.
If the source stayed stopped and you have checked for interrupted work, you
can run `sudo /srv/runtap/runtap-host resume-restored` directly after restore.

## Upgrade

[Back up](#back-up) the running instance. [Verify and extract](#verify-and-extract-a-release)
the new release in a fresh folder. Run its upgrade command, then compare
both installed and running versions with the new `Runtap/VERSION`.

```bash
sudo ./Runtap/runtap-host upgrade
sudo /srv/runtap/runtap-host status
```

Runtap checks the profile format and HTTPS origin before replacing the
running instance. This release requires `runtap/8`. For another format,
keep the matching release and use a fresh data directory for a new instance.
Restore complete backups with their matching release and origin.

An interrupted upgrade leaves the installed command in place. If status
shows a pending version, run `sudo /srv/runtap/runtap-host upgrade` to
finish it. If Docker lost its image, run the upgrade from the matching
extracted archive. Runtap stops claiming work and interrupts unanswered forms during shutdown.
It allows up to 3 seconds for HTTP requests and 17 more for background work.
Docker allows 25 seconds before forcing a stop. Repeat the public readiness
check and read the earlier Ledger entry. Check Activity for interrupted work
before repeating any external action. To roll back, restore the pre-upgrade backup with its matching release.

## Restore on a fresh server

Prepare the server and [extract the release that created the backup](#verify-and-extract-a-release).
Skip `install`. Copy a trusted backup to a private path on the server.
Restore leaves the services stopped.

```bash
sudo ./Runtap/runtap-host restore /var/backups/runtap/backup.tgz
```

Stop the old instance with `sudo /srv/runtap/runtap-host stop`. Keep access
to the replacement limited to trusted reviewers. The backup includes the
sessions, grants, and permissions in effect when you took it. Point the
original DNS name at the replacement and run `sudo /srv/runtap/runtap-host start`.
This opens the dashboard for review. Jobs, tool calls, and webhooks stay
on hold across restarts. You cannot switch releases until you resume.
If Docker loses the image, run `sudo ./Runtap/runtap-host upgrade` from
the matching release to reload it. The hold stays in place.

For same-server recovery, choose a new directory. Set `RUNTAP_DATA` when you
run an extracted archive's installer, restore or upgrade command. The installed
command uses its own directory automatically.
Keep the original data until recovery is verified.

```bash
sudo env RUNTAP_DATA=/srv/recovered ./Runtap/runtap-host restore /var/backups/runtap/backup.tgz
sudo /srv/recovered/runtap-host start
```

### Review restored work

An action that appears pending in a backup may have finished on the old
server after the backup. Resuming can repeat that action. The restored
history alone cannot tell you what happened.

1. Sign in. Ask each member to sign in and compare their work with
   provider records and any later history from the old server. Only
   they can see their personal schedules.
   If an owner left, check **Workspace → Members**. If the backup restored
   their access, revoke it first. This stops their personal work and
   removes account links. App-owned work can still run after you resume.
   Assign their apps to an active editor or take ownership if none remain.
   Check the app’s pending work with the new owner.
2. In **Automations**, pause recurring schedules that could repeat work.
   In each app's **Runs**, cancel pending runs or terminate workflows that
   might already have run. Do the same for work that needs a removed
   account. Pausing a schedule leaves existing runs in place.
3. Check webhook deliveries with the provider and recipients. In
   **Connections**, revoke grants for subscriptions that should no longer
   deliver events. Check for access revoked after the backup.
4. If you cannot account for an action, keep the hold in place. Once it
   is safe to run all remaining work, use the installed command in the
   restored directory. Replace `/srv/runtap` below if you chose a different
   directory. Overdue jobs can run immediately.

```bash
sudo /srv/runtap/runtap-host resume-restored
sudo /srv/runtap/runtap-host status
```

Check that `/ready` returns 204. Refresh the dashboard and check the run
history. Reconnect any missing accounts before reactivating schedules.
Recreate cancelled runs only after checking which actions are still needed.
Confirm that your agent can read the original Ledger entry.

## Remove

Back up first. Run `sudo /srv/runtap/runtap-host stop` to remove both containers.
This leaves the data directory and Docker images in place. After confirming
the backup, remove the private data and any images you no longer need. Retire the DNS record and close unused ports.
