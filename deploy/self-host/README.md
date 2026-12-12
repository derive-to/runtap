# Build the Linux distribution

Run from the repository root with a native Linux Docker Engine, Compose,
Python 3.11+ and a verified independent catalog archive. Use a fresh checkout
and a distinct image tag per release. See [Self-host](../../SELF-HOST.md)
for installation.

```bash
set -eo pipefail
mkdir catalog-release
tar -xzf /path/to/verified-catalog.tar.gz -C catalog-release
chmod -R a+rX catalog-release
tag="runtap:$(git rev-parse --short=12 HEAD)-$(uname -m)-$(sha256sum catalog-release/index.json | cut -c1-12)"
docker build --target with-catalog -f deploy/self-host/Dockerfile -t "$tag" .
docker save "$tag" | gzip > image.tar.gz
output="runtap-linux-$(docker image inspect "$tag" --format '{{.Architecture}}').tar.gz"
python3 deploy/self-host/distribute.py image.tar.gz "$output"
sha256sum "$output"
```

Distribute the outer archive. Share its checksum through a trusted channel.

## Exercise HTTPS on loopback

The proof uses a disposable deployment. It enrolls an operator over HTTPS,
calls Ledger through scoped MCP OAuth, redeploys the image and restores the
profile into a fresh directory. It checks GitHub and PostHog catalog builds,
the recovered session, grant, scheduled run and app data. On an AppArmor host, add `RUNTAP_TEST_APPARMOR=1` to the environment.

```bash
mkdir verify
tar -xzf "$output" -C verify
sudo env RUNTAP_TEST_HTTP_PORT=18080 RUNTAP_TEST_HTTPS_PORT=18443 \
  RUNTAP_TEST_RELEASE="$PWD/verify/Runtap" python3 deploy/self-host/prove.py
```

Omit the release variable for a standalone source build without the independent
catalog. The source proof requires the AppArmor profile to be installed in advance
on AppArmor hosts. Run the [Linux runner proof](runner/README.md) on the Docker host.
Public HTTPS and remote clients require a separate deployment test.
