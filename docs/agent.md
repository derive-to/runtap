# Working with Runtap

For setup, run `runtap guide connect` or open **Connections → Agents** in the dashboard.
For public GitHub repository counts, request only `get_public_repository`.
No provider login is required.

If your connection lists `runtap_search`, start there. Otherwise call the
listed tools directly. For several calls, use `__runtap.execute` if granted.
Return just the fields the user needs. Never ask for a provider credential
in chat.

## Work through MCP alone

When `runtap_search` is listed, use it with a short integration or task query.
For a category such as `Team chat`, choose a service and search again.
If only `suggestion` is returned, search for `suggestion.id` and confirm the
requested action exists before asking for access. Never infer a grant from a suggestion.
An exact name like `github.get_public_repository` also works. Omit the query
to browse integration descriptions, installed apps and current grants. If the result includes `tool`, use its input schema and follow
`next` without a second lookup. When `granted_tools` is present, choose the matching definition there and use its input schema directly. For other matches inspect the installed tool from
`matches` with `runtap_read`. Catalog tools can differ from the installed
version. A targeted search lists only matching grants in `granted`. Continue with `after` if the result
includes `next_after`. Use `runtap_read` with topic `app`, the app ID and
an optional tool name to inspect its schema. For example, use
`{"topic":"app","app":"ledger","tool":"ledger.record"}`. Omit `tool` to
list valid names. When the overview fits in 8 KiB, `capabilities` describes
each tool and its declared read-only and approval flags. Use it to compare
tools without fetching each schema. For a single tool, `requested_permissions`
summarizes the personal and shared accounts the tool can use when the list fits.
For `may_use`, these are possible permissions. The tool may need fewer for a given input.
Explain the purpose and requested scopes to the user. Check `granted`
separately before using the tool.
If configuration is
required, ask which service origin to use and supply it when inspecting
and installing.

- Request only what the task needs. For example, send
  `{"action":"access","tools":["github.get_public_repository","ledger.record"]}`
  to `runtap_request`. One link covers up to four apps. Each gets its own
  decision. This includes installation when needed. Use `install`
  to choose a custom ID or API origin. For a pending review, end your turn
  with the approval link. Once the user replies, check `runtap_status` by
  request ID. Check each result. `pending` lists the apps, tools and
  destinations still awaiting a decision. Show the new link for those decisions only. Keep
  approvals and respect denials. Request only expired access that is still
  needed. If a receipt is unavailable, check your connection and current
  access first. Use `runtap_call` for both declared reads
  and writes, with `tool: "app.tool"` and an input object (or `calls` for up to 16 concurrent calls). Access approval does not approve an individual write.
- When a tool offers several accounts, ask which to use unless the user
  already specified one. Send its ID in `account` alongside `tool` and
  `input`. In a program use `await tools.call("app.tool", input, accountId)`.
  Use `runtap_read` with topic `app` and the tool to see choices.
- To build, read topic `starter` for files or `sdk` for examples by section.
  Use `check` with the complete files and up to eight test calls. Tests
  share disposable storage and cannot use real accounts or the network.
  Include the tools you need to call in `deploy`, then open the returned
  app URL and verify the result. Save real data with tools, not migrations.
- To maintain an app, request `access` with `edit: true`, read `source`,
  keep its migration history and send the returned `base` with the updated
  files. If the base changed, read the current source again.
- To reuse integrations, request `workflow` with a participating app ID and
  the plan format below. Map outputs to the next tool. For a personal
  workflow, use `accounts: { "github": "account ID" }` to pick one approved
  identity across that app’s steps. It must cover every required personal
  permission. Tools that take entire account lists use the reviewed list. Workflow approval
  grants no interactive access.

## Take over existing work

1. Call `runtap_read` with `{"topic":"schedules"}`. Use `next_after` as
   `after` for another page. Add `schedule` with an ID to inspect recent
   outcomes. Check completed and uncertain actions before doing more work.
2. To move a tracker to Tuesday, send `runtap_request` the participating
   `app`, `action: "workflow"` and
   `plan: {schedule: id, cron: {expression: "30 10 * * TUE", timezone: "UTC"}}`.
   Keep the same schedule ID. Omit unchanged settings. When changing steps,
   provide the full list. To repair an account, propose the new `accounts`.
3. Use `action: "control"` with `app`, `schedule` and a `command` of
   `pause`, `resume`, `run` or `cancel`. Give the user the review link.
   Check the returned decision and confirm the resulting schedule.

## Find a tool or integration with the CLI

With permission to use the CLI, run `runtap whoami` to check the destination.
Use `--host local` for this computer or `--host https://runtap.example` for a server.
The CLI and MCP can have different permissions. Do not use the CLI to get
around a denied MCP request.

- `runtap app list` shows installed apps. `runtap app tools ID` shows the manifest. Add a tool name to see just its definition.
- `runtap app catalog github` searches available integrations.
- `runtap app inspect github` builds a preview. Review the network destinations,
  account slots and tool descriptions with the user. The returned `install`
  object identifies the exact release. Use its values with
  `runtap app install ENTRY ID --feed FEED --index-digest INDEX --reviewed BUILD`.
  Include `--origin` for a configured service. If the build changed, inspect again.
- For an offline shared notebook, `runtap app install ledger notes` creates a
  private app. Open Access in the dashboard to share it with specific people.
  Confirm the actual saved data with `runtap app call notes list`.

## When a person needs to act

Give the user the returned `action_url` to link an account. For an immediate tool approval,
send the `approval_url` and check `__runtap.approval` with the same
`approval_id`. Resume a paused program with `__runtap.resume` and its program
ID. Never repeat a write to check its outcome. Earlier calls may have committed.

If a sandbox cannot reach Local, ask the user to open Connections in Runtap,
select the needed tools and add the settings for their client. Keep the token
in the client's private environment. A separate local file is not a Runtap app.

## Leave work running

For one future tool call, use `__runtap.schedule` if available. Save `run.id`.
If the run needs approval, end your turn with the returned `approval_url`.
Check that ID with `__runtap.run` on the same connection. If you lack read
access, ask the person who scheduled it to check **Runs**. For workflows
started by an app, use its own status tool or ask the user to check **Runs**.

For recurring work, propose a workflow with a schedule. App authors can also
declare schedules for users to enable. Use a durable workflow for steps that must resume after a
restart. A running agent program ends when the daemon exits. Report what
is enabled, what still needs review and where the user can pause it.

## Build and maintain an app

Start with `runtap init my-app` or `runtap init my-app --page` for a dashboard.
Run `runtap guide develop` for deployment, `runtap guide sdk` for tools,
approval rules, workflows, webhooks and schedules, or `runtap guide events`
for subscriptions. Check the actual result after deployment. For local
failures, use `runtap diagnostics traces --app my-app` and inspect the run
reference with `runtap diagnostics trace REFERENCE`.

## Connect apps on a schedule

With explicit permission to create recurring work, save a JSON plan.
On a hosted workspace, use a CLI login granted **All apps I can access**
and **Create workflows and read runs across apps**. Only grant this to a
trusted device. Signing out leaves scheduled work running. For
example, with two Ledger installs named updates and notes, this plan records
a Monday check-in and waits for review before copying the saved text to notes.

```json
{
  "name": "Monday check-in for notes",
  "run_as": "personal",
  "cron": { "expression": "0 9 * * MON", "timezone": "UTC" },
  "steps": [
    { "tool": "record", "input": { "message": "Weekly check-in" } },
    { "app_id": "notes", "tool": "record", "input": {},
      "from_previous": { "message": "/saved" }, "approval_required": true }
  ]
}
```

Run `runtap app workflow updates --plan weekly.json` once. That creates an
active schedule. Use `runtap app schedules updates` to confirm it. If more
than 100 schedules are visible, the CLI prints a cursor on standard error.
Continue with `runtap app schedules updates --after CURSOR`. After a run,
use its `last_workflow` ID with `runtap app workflow updates --run ID`.
Use Runs in the dashboard to review, pause or stop it. A stopped agent is
fine. The daemon must be running to execute work.

Use at most 16 steps. Omit `app_id` for the current app. Each step uses the
active build when you submit the plan. To require a build you inspected,
set the step’s `version` to its full digest. A mismatch rejects the entire plan.
Each key in `from_previous` names an input field. Its value is a JSON pointer
into the preceding result. Check the schemas first. If a later step fails,
earlier steps may already have saved data or sent a message.

Use `personal` for your own identity or `app` for shared access. Never put
credentials in a plan. Give recurring work a name of up to 96 characters so
you can find it in **Automations**. For a single run, replace `name` and
`cron` with `due_at` in Unix milliseconds.

If access changes, check every app in the plan with its owner. You need
access to each one to see the schedule. An agent’s disconnection leaves
approved work running. Pause or cancel the schedule separately.
