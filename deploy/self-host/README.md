# Build the Linux distribution

Use Git, a native Linux Docker Engine with BuildKit and Compose, and
Python 3.12+. From a clean checkout, [obtain the catalog](../../DEVELOPMENT.md#obtain-the-catalog)
and set `CATALOG` to its path. The builder verifies the archive’s SHA-256 and uses the committed source as the Docker context.
Before packaging, it checks the image’s CLI version against the Git revision and reads every catalog file
as the runtime user to verify its checksum.

```bash
set -eo pipefail
python3 deploy/self-host/package.py --catalog "$CATALOG"
output="dist/runtap-linux-$(docker version --format '{{.Server.Arch}}')-$(git rev-parse --short=12 HEAD).tar.gz"
sha256sum "$output"
```

Distribute the outer archive. Share its checksum through a trusted channel.
Keep this exact file with its backups. The builder refuses to replace it. To
rebuild the same revision, choose a fresh directory with `--output`.

## Exercise HTTPS on loopback

The proof uses a disposable deployment. It enrolls an operator over HTTPS,
calls Ledger through scoped MCP OAuth, redeploys the image and restores the
profile into a fresh directory. It checks GitHub and PostHog catalog builds,
the recovered session, grant, scheduled run and app data. It interrupts an
upgrade, checks that a mismatched release cannot resume it, retries from the
installed command and exercises recovery after queue storage becomes unavailable.
It restores a backup taken before an already completed job, cancels the
restored run during review, and checks migration from a stopped instance.
On an AppArmor host, add `RUNTAP_TEST_APPARMOR=1` to the environment.

```bash
mkdir verify
tar -xzf "$output" -C verify
sudo env RUNTAP_TEST_HTTP_PORT=18080 RUNTAP_TEST_HTTPS_PORT=18443 \
  RUNTAP_TEST_RELEASE="$PWD/verify/Runtap" python3 deploy/self-host/prove.py
```

To prove an upgrade between builds, also set `RUNTAP_TEST_PREVIOUS` to the
absolute path of another extracted Linux release's `Runtap` directory. The proof
installs it first, takes a backup, verifies a new image with the same grant and
data, and finally restores the earlier image and original records.

Omit the release variable for a standalone source build without the independent
catalog. Both paths load the AppArmor profile on hosts that use it. Run the [Linux runner proof](runner/README.md) on the Docker host.
Public HTTPS and remote clients require a separate deployment test.
