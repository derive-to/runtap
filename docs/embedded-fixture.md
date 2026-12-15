# Run the private Linear proof

Use the Derive V2 fixture launcher. It creates a dedicated profile, private vault key,
one synthetic account and a separate grant for one workspace member. No Linear
account or network access is necessary. Never supply real provider credentials.

The launcher sets `RUNTAP_MODE=embedded-fixture`, `RUNTAP_FIXTURE_FILE`,
`RUNTAP_PROFILE`, `RUNTAP_RUNNER_ASSETS`, `RUNTAP_CATALOG_DIR` and
`RUNTAP_VAULT_KEY_FILE`. Run `runtap host --origin https://localhost:19443 --bind 127.0.0.1:9080`.
The host accepts only loopback. It serves private readiness and MCP POST requests.
It never starts the local operator, app administration, scheduler or a second approval path.

The private JSON file contains installation, owner, binding and tokenHash as 64 hex
characters each, a positive generation and an expiry named expires in Unix seconds.
Use independent random values for the installation, binding and bearer. Runtap gets
only SHA-256 of the bearer. The owner is SHA-256 of the UTF-8 JSON array
[installation, workspace, "person", person, "linear"]. Use compact JSON.

Send the bearer, X-Derive-Owner and a fresh 32-hex X-Derive-Request-Id on MCP
requests. Only linear.get_issue with id ENG-42 runs. The catalog version in
deploy/catalog.lock pins the app source. Runtap checks the account slot and tool
before it serves requests. The runner uses the real app. Its only capability returns
a synthetic GraphQL response after 500 ms. It never forwards a request.

To exercise revocation, wait for phase=provider in the private log. On this
disposable profile only, run the following command before the answer arrives.

```sh
sqlite3 "$RUNTAP_PROFILE/embedded.sqlite" 'UPDATE binding SET revoked=1 WHERE id=1;'
```

Expect no data, readiness 503 and no second provider call. Restart must fail.
Use a fresh fixture after revocation or expiry. Stop the host before retiring
the profile. An existing profile cannot switch modes. Never convert a restored
or production installation to this proof.
