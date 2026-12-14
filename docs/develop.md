# Develop an app

## Try a tool before deployment

Create an app and run it without an account, running instance or Git commit.
You need Git and the installed Runtap CLI.

```sh
runtap init my-app
cd my-app
runtap check greet --input '{"name":"Ada"}'
```

Expect `{"greeting":"Hello, Ada!"}`. Edit `app.ts` and try a different greeting.
Each check builds Git-visible working files, validates the manifest and tool
schemas and runs migrations in a fresh temporary database. You can try
SQL-backed tools. External requests, account access and actions that need
approval stop before the effect. Each invocation discards its test data.

Run `runtap check` without a tool to inspect declared accounts, public
origins and approval policies. The check is offline. It cannot verify
a deployed app's migration history, credentials or provider availability.
For TypeScript diagnostics use your editor or `tsc --noEmit`.
The SDK types come with the starter. Run `runtap sdk` to restore them after
cloning. See [the SDK](../sdk/README.md) for workflows and scheduled work.

## When writes commit

Ask for input before accessing storage. Keep related changes in one SQL
operation when possible. A later exception can leave earlier writes in place.

- Ordinary calls commit each SQL operation separately. This keeps a slow
  provider request from holding the database writer.
- An app that declares events commits writes and emitted events together on
  success. A scheduled local write commits its recovery receipt with the data.
  An app-authored workflow commits each local mutation at its own checkpoint.
  In these cases the host starts a transaction on first use and can roll it
  back if the step fails.
- Give a SQL-only tool `network: {}` so a scheduled write stays local even
  if you add workflows or integrations later. Without a per-tool restriction,
  a writable tool can start or stop workflows declared by the app. Those
  actions can outlive a failure and SQL operations may already have committed.
- A workflow can use the app’s accounts. Changing a linked account while
  the workflow sleeps can stop it on resume, even when its next step uses
  a different account. Check completed steps before starting a replacement.
- An external send can succeed even if its response gets lost. Use a provider
  idempotency key when available. Check the destination before retrying an
  uncertain run. A rate limit on a GET can leave the next occurrence active.
  A POST can change data even if the app labels it a read or the server
  returns a rate limit. Runtap suspends the schedule when it cannot rule
  out a write.

## Deploy a Git commit

Start Runtap or [sign in to a hosted workspace](integrations.md#connect-a-hosted-cli-or-an-agent).
Check the destination with `runtap whoami`. If Git requests an identity,
set `git config user.name` and `git config user.email` in this checkout.

```sh
git add .
git commit -m 'Initial app'
runtap deploy --new
runtap app call my-app greet --input '{"name":"Ada"}'
```

`--new` creates a private app only if the commit builds and activates.
It refuses to overwrite an existing app. For hosted creation, sign in
with **All apps I can access** and terminal approvals.

For updates, commit your changes and use `runtap deploy`. It requires
a clean checkout. `runtap init` saves the default app ID in local Git
configuration so renaming the directory is safe.
After cloning, for a different target, or from a subdirectory, use
`runtap deploy my-app`. Set a default for a clone with
`git config --local runtap.app my-app`. The app's **Deployments** tab shows
the active build digest and its Git commit.

For an existing app, copy the command from **Deployments** to target the
hosted workspace or local profile open in your browser. The local CLI runs
as the profile operator. To deploy as an invited local user, use
[an app token](#stage-or-deploy-from-ci).

### Build a dashboard

Run `runtap init updates --page` to start with a working dashboard. In
`updates`, try `runtap check record --input '{"message":"Test"}'`. Commit the
files and run `runtap deploy --new`. Save a persistent note with
`runtap app call updates record --input '{"message":"First update"}'`.
Choose **updates** in **Apps** to open the dashboard. Use **App details**
to run individual tools, view runs or manage the deployment.

Edit `page.html` to change the view and `app.ts` to add tools. The page is
sandboxed. Use the included `call(tool, input)` helper to invoke this
app's tools as the signed-in viewer. It sends a request over a new
MessageChannel to the host, which checks the page version and access.
Keep provider calls and account access in tools. The sandbox blocks form submissions. Use a button with
`type="button"` and a click handler, as in the starter. For typed tool
inputs use a schema declared `as const` and `Input<typeof schema>` on
the handler argument. Render returned text with
`textContent`. Commit and deploy again to refresh the page.

### Stage a single file

To stage a single file without a Git checkout, first reserve the ID with
`runtap app create my-app`. Use `runtap app stage my-app app.ts` and pass
the returned revision to `runtap app publish my-app REVISION`. Staging
replaces the entire working source. When updating, get the current revision with
`runtap app export my-app` and pass it as `--base REVISION` to `app stage`.
Export returns the staged source, or the active source when the app has no
staged revision. Staging keeps the current source, up to two unused revisions by first upload date and the sources of retained builds. Keep your full history in Git.

### Review a deployment or roll back

A deployment that changes permissions, applies migrations, or affects pinned
work can require review. The active build continues serving calls while the
review is pending. A workflow keeps its starting build. Let running workflows
finish before a database migration. Later steps from the old build stop before
accessing the new schema. Completed writes keep their original receipts.

In **Deployments**, choose the build under **Retained build** and select
**Activate build**. In the review, open **Database changes** to see each new
SQL statement. Back up the instance before a destructive change. Activating
a previous build cannot undo a migration.
Use the same steps to reactivate an earlier build. Runtap checks that the
selected build supports the app's current database schema.

From the CLI, use `runtap app versions my-app` to find retained build digests.
Use `runtap app activate my-app DIGEST` to request activation. When a CLI
deployment or activation requires review, inspect the proposal in its JSON
output. Confirm the exact review with
`runtap app approve-deploy my-app REVIEW_TOKEN`. If the source, active version,
or affected work changes, request a fresh review. Activating a different
build invalidates a pending review.

If a new commit produces the same executable, manifest, and served page
files, the deployment keeps the original build and commit. Pinned work
continues. The CI deploy response includes `runtap-deployment: unchanged`.

## Stage or deploy from CI

Open **Deployments** and expand **App tokens**. Create a **Stage source only**
token to read and upload the working revision. Create a **CI deployment** token
to submit a build for activation. Each token applies to one app and expires on
its configured date. Save it in your CI secret store when it appears. To cancel
access sooner, select **Revoke token**.

Set `RUNTAP_APP` to the app ID. For a hosted workspace, set `RUNTAP_ORIGIN`
to its HTTPS origin. For a local profile, run on the same computer and use
the dashboard's loopback origin, including its port, such as `http://127.0.0.1:8123`.
Use Bash, curl, jq, and the Runtap CLI in a clean Git checkout. Define this helper
in your CI job to send the token as a request header.

```bash
set -euo pipefail
set +x

endpoint="${RUNTAP_ORIGIN%/}/api/deploy/${RUNTAP_APP}"

request() {
  local token=$1
  shift
  curl --fail-with-body --silent --show-error \
    --config <(printf 'header = "Authorization: Bearer %s"\n' "$token") "$@"
}
```

With a staging token in `RUNTAP_STAGE_TOKEN`, read the current revision and
include it in the upload. A concurrent source change returns a conflict.

```bash
revision=$(request "$RUNTAP_STAGE_TOKEN" "$endpoint/source" | jq -c '.revision')

runtap app snapshot-git . |
  jq --argjson revision "$revision" '. + {revision: $revision}' |
  request "$RUNTAP_STAGE_TOKEN" --request PUT --json @- "$endpoint/source"
```

An editor can deploy the resulting revision from **Deployments**. To build
and request activation directly from the checkout, use a CI deployment token
in `RUNTAP_DEPLOY_TOKEN`.

```bash
result=$(runtap app snapshot-git . |
  request "$RUNTAP_DEPLOY_TOKEN" --json @- "$endpoint/deploy")

jq . <<<"$result"
jq -e 'has("review") | not' <<<"$result" >/dev/null
```

HTTP 200 returns the active build. HTTP 202 returns a review and the candidate
digest. The final jq check fails the job when a review is pending. An editor
can select that digest in **Deployments** and confirm activation there.

## Copy an app

Open an app you can edit and select **Make a copy** under **Deployments**, or run
`runtap app copy notes notes-copy`. The copy starts with its own app ID, private
access, and empty tables. Configure sharing, account links, and scheduled runs
for the copy separately.
