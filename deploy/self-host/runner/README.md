# Linux runner

The release image packages pinned esbuild, Workerd, and bubblewrap for native
Linux ARM64 and AMD64. The host checks their digests and read-only mounts.
Each build or invocation runs in its own bubblewrap sandbox with limited
filesystem access and a private network namespace. The runtime can reach its
private broker over Unix IPC.

Use the release Compose security settings. The daemon runs as an unprivileged
user with a read-only image root, dropped capabilities, and the release seccomp
profile. The outer profile permits unprivileged namespace creation and the
mount operations required by bubblewrap. The guest filter constrains the
process after setup. [Seccomp profile](seccomp.json) · [Profile license](seccomp-LICENSE)

## Verify isolation

Run the proof from the repository root on a native Docker Engine. It checks
launcher startup, a native app call, a scoped provider request, and the persisted
result. A compiled witness checks allowed file and IPC access, isolation from
daemon state, and guest cleanup on cancellation.

```sh
deploy/self-host/runner/prove.sh
```

On an AppArmor host, load the policy using the deployment instructions and
run the proof with the named profile. [Host deployment](../../../SELF-HOST.md)

```sh
policy=$(sha256sum deploy/self-host/runner/apparmor | cut -c1-16)
RUNTAP_TEST_APPARMOR="runtap-container-$policy" deploy/self-host/runner/prove.sh
```
