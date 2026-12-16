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
- `RUNTAP_VAULT_KEY` or `RUNTAP_VAULT_KEY_FILE`: 32-byte (64-hex) vault master key or comma-separated keyring (`k2:<64hex>,k1:<64hex>`, primary first for zero-downtime rotation; only Runtap sees this)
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
- `POST /internal/seal` (`{ owner, app, origin?, slot?, generation, token?, fields?, verify? }`) — optionally verify slot health, seal credentials with the primary `vault.key` (`rtv1:<kid>:...`), and return `{ app, slot, generation, sealed, tools }`
- `POST /internal/rewrap` (`{ owner, app, slot, generation, credential }`) — re-seal an existing `rtv1:...` blob under the primary key in the keyring; returns `{ sealed, rotated }` for zero-downtime key rotation
- `POST /internal/oauth/start` (`{ app, origin?, slot, redirect_uri, client_id, client_secret?, state }`) — start a stateless PKCE OAuth flow; returns `{ authorize_url, verifier_sealed }`
- `POST /internal/oauth/exchange` (`{ owner, app, origin?, slot, generation, code, state, verifier_sealed }`) — exchange the authorization code and seal the OAuth token bundle (`rtv1:<kid>:...`)
- `POST /mcp` (`Authorization: Bearer <internal_secret>`, `X-Derive-Owner`, `X-Derive-Request-Id`, `X-Runtap-App`, `X-Runtap-Generation`, optional `X-Runtap-Slot`, `X-Runtap-Origin`, `X-Runtap-Credential`) — verifies AEAD credential in RAM and executes `tools/list` / `tools/call` inside `workerd` (`WorkerPool`) with `auth_placement` injection, secret-leak scanning, and automatic OAuth refresh (returns `x-runtap-refreshed-credential: rtv1:...` when a token rotates mid-call).

## Host protocol v2

Prepare a catalog app before accepting it. A v2 response includes `protocol_version: 2`,
the source digest, normalized origin, account scope, OAuth scopes, and each tool's
network, approval, input and output declarations. A host must review changes before use.

Send the accepted digest in `X-Runtap-Digest` and a stable product and workspace
namespace in `X-Runtap-Tenant`. Include the binding, digest and normalized origin
in the opaque owner used to seal, exchange, refresh and call. Keep that owner stable
for a binding generation. Runtap checks the digest and isolates temporary data by
tenant, owner, slot, generation, origin, app and digest.

Digest-bound reads accept GET and HEAD. POST requires a reviewed query protocol.
The broker accepts query operations at the Linear GraphQL endpoint and the Notion
search and data source query endpoints. Other POST reads require broker support.

OAuth exchange returns `expires_at` in Unix seconds or null, plus `refreshable`.
Before expiry, claim an exclusive refresh lease in the host database. Send
`owner, app, origin, slot, generation, digest, credential` to
`POST /internal/oauth/refresh`. Save the returned `sealed`, `expires_at` and
`refreshable` only if the binding generation, credential revision and lease still match.
If the response is lost, require reconnection. Digest-bound MCP calls never rotate tokens.
The implicit rotation header remains available for older hosts.

Control errors and MCP error data include a phase and code where available.
If the provider might have received a write, record the unknown outcome and stop.
