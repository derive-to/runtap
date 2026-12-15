# Stateless Embedded Mode (`RUNTAP_MODE=embedded`)

When run with `RUNTAP_MODE=embedded`, Runtap acts as a **100% stateless** loopback execution
plane and AEAD credential sealer for a host control plane such as Derive v2.

It has **zero databases and zero persistent volumes**:
- External provider credentials are sealed with Runtap's `vault.key` (AES-256-GCM, AAD bound
  to `(owner, app, slot, generation)`) into opaque `rtv1:...` ciphertext blobs stored in the
  host control plane's own database.
- Catalog and custom apps are built and cached in RAM / ephemeral `/tmp` on demand.
- Revocation is a single atomic delete/disable in the host's database — zero split-brain.

## Required Environment

- `RUNTAP_MODE=embedded`
- `RUNTAP_RUNNER_ASSETS`: pinned `esbuild` and `workerd` binaries
- `RUNTAP_VAULT_KEY` or `RUNTAP_VAULT_KEY_FILE`: 32-byte (64-hex) vault master key (only Runtap sees this)
- `RUNTAP_EMBEDDED_SECRET` or `RUNTAP_EMBEDDED_SECRET_FILE`: shared loopback control secret (min 32 chars)
- `RUNTAP_CATALOG_DIR` (optional): local catalog directory for building catalog integrations

Start with:

```sh
runtap host --bind 127.0.0.1:9080
```

## Endpoints

- `GET /ready` → `204 No Content`
- `GET /internal/catalog` (`X-Runtap-Internal`, rejects `Origin`) — list available catalog apps
- `POST /internal/apps/{id}/prepare` (`{ origin?: string }`) — build/cache catalog app in RAM and return slots + tools
- `POST /internal/apps/{id}/source` (`{ files: [{ path, bytes }] }`) — build/cache custom app source in RAM
- `POST /internal/seal` (`{ owner, app, origin?, slot?, generation, token?, fields?, verify? }`) — optionally verify slot health, seal credentials with `vault.key`, and return `{ app, slot, generation, sealed, tools }`
- `POST /mcp` (`Authorization: Bearer <internal_secret>`, `X-Derive-Owner`, `X-Derive-Request-Id`, `X-Runtap-App`, `X-Runtap-Generation`, optional `X-Runtap-Slot`, `X-Runtap-Origin`, `X-Runtap-Credential`) — verifies AEAD credential in RAM and executes `tools/list` / `tools/call` inside `workerd` (`WorkerPool`) with `auth_placement` injection and secret-leak scanning.
