import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { dashboardSession } from "./dashboard.mjs";

export async function selectedWorkflows({ page, origin, restart, call, profileDatabase }) {
  const evidence = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
  const app = "inbox";
  const service = "https://runtap-account-fixture.invalid";
  const { api, authorize } = dashboardSession(page, origin);
  const path = "apps/" + app;
  const code = `import {defineApp,workflow} from "@runtap/sdk";
    async function readAccounts(ctx) {
      const ids=async slot=>(await ctx.accounts(slot)).map(x=>x.id).sort();
      return {personal:await ids('inbox'),shared:await ids('board'),archive:await ids('archive')};
    }
    export default defineApp({
      accounts:{archive:{origin:'${service}',scope:'personal',many:true},inbox:{origin:'${service}',scope:'personal',many:true},board:{origin:'${service}',scope:'app',many:true}},
      publicOrigins:["https://docs.example.com"],
      migrations:["CREATE TABLE delivered(ids TEXT)"],
      schedules:{checkin:{tool:"report",input:{purpose:"Team check-in"},run_as:"personal",cadence:{every_seconds:3600}}},
      workflows:{other:workflow({input:{type:"object"}},async()=>({ok:true})),
        collect:workflow({input:{type:"object"}},async({step})=>step.do("inspect",readAccounts))},
      tools:{
        start:{input:{type:"object"},run:({workflows},input)=>workflows.start({workflow:"collect",input,key:"weekly-child"})},
        children:{readOnly:true,input:{type:"object"},run:async({workflows})=>({ids:(await workflows.list()).items.map(x=>x.id)})},
        summary:{readOnly:true,network:{publicOrigins:["https://docs.example.com"]},input:{type:"object"},run:(_,input)=>input},
        gate:{readOnly:true,network:{},input:{type:"object"},run:()=>({ready:true})},
        readInbox:{readOnly:true,network:{accounts:['inbox']},input:{type:"object"},run:async(ctx)=>({seen:(await ctx.accounts('inbox')).length})},
        archive:{readOnly:true,network:{accounts:['archive']},input:{type:"object"},run:async(ctx)=>({seen:(await ctx.accounts('archive')).length})},
        inspect:{readOnly:true,input:{type:"object"},run:readAccounts},
        report:{input:{type:'object',properties:{}},async run(ctx){
          const result=await readAccounts(ctx);
          await ctx.sql.execute("INSERT INTO delivered VALUES (?)",[JSON.stringify(result)]);
          return result;
        }},
        history:{readOnly:true,input:{type:'object',properties:{}},async run(ctx){
          return {rows:(await ctx.sql.query('SELECT ids FROM delivered ORDER BY rowid')).map(x=>JSON.parse(x.ids))};
        }}
      }
    });`;
  await api("apps", "POST", { id: app });
  const source = await api(path + "/source", "PUT", {
    files: [{ path: "app.ts", base64: Buffer.from(code).toString("base64") }],
  });
  await api(path + "/deploy", "POST", source);
  const connect = async (label, slot) => {
    const { id } = await api("accounts", "POST", { label, origin: service, token: randomBytes(32).toString("hex") });
    await api(path + "/accounts/" + slot, "PUT", { account: id });
    return id;
  };
  const work = await connect("Work", "inbox");
  const home = await connect("Personal", "inbox");
  const team = await connect("Team", "board");
  const impact = id => api("accounts/" + id + "/impact");
  const { client, client_id, select } = await authorize("My work agent", { workspace: true }, { app, account: work });
  const toolInfo = async tool =>
    (await client.callTool({ name: "runtap_read", arguments: { topic: "app", app, tool } })).structuredContent;
  const unrestricted = await toolInfo("inspect");
  assert.equal(unrestricted.account, "may_use");
  assert.deepEqual(unrestricted.requested_permissions, {
    archive: { access: "personal" }, board: { access: "shared" }, inbox: { access: "personal" },
  });
  assert.deepEqual((await toolInfo("readInbox")).requested_permissions, { inbox: { access: "personal" } });
  assert.equal((await toolInfo("gate")).requested_permissions, undefined);
  console.log("PASS agent permission summaries follow host account access for unrestricted, scoped and offline tools.");
  const schedule = async (plan) =>
    (await client.callTool({ name: "runtap_request", arguments: { action: "workflow", app, plan } })).structuredContent;
  const read = (proposal) => api("mcp/requests/" + proposal.request_id);
  const staleDecision = async (proposal, message) => {
    const outcome = await api("mcp/requests/" + proposal.request_id, "POST", { approve: true }, 200);
    assert.equal(outcome.status, "failed");
    assert.match(outcome.error, message);
    await api("mcp/requests/" + proposal.request_id, "POST", { approve: true }, 409);
  };
  const review = async (proposal) => {
    const { review } = await read(proposal);
    const workflow = review.workflow ?? review.control.execution;
    assert.deepEqual(
      workflow.apps.inbox.accounts.map(({ slot, label }) => [slot, label]),
      [
        ["archive", null],
        ["board", "Team"],
        ["inbox", "Work"],
      ],
    );
    assert.equal(workflow.selected_accounts, true);
    assert.ok(!JSON.stringify(workflow).includes(home));
  };
  const approve = async (proposal, screenshot) => {
    await review(proposal);
    await page.goto(proposal.approval_url);
    await page.getByText(/Only the personal accounts shown/).waitFor();
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
    if (screenshot) await page.getByRole("heading", { name: "Work report · Hourly", exact: true }).waitFor();
    if (evidence && screenshot) await page.screenshot({ path: evidence + "/" + screenshot + ".png", fullPage: true });
    await page.getByRole("button", { name: "Approve request", exact: true }).click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const receipt = await read(proposal);
    assert.equal(receipt.status, "approved");
    return receipt;
  };
  const plan = {
    run_as: "personal",
    name: "Work report",
    every_seconds: 3600,
    due_at: Date.now() + 3_600_000,
    steps: [{ tool: "report", input: {} }],
  };
  const once = (tool, approval_required = false) =>
    schedule({ run_as: "personal", due_at: Date.now(), steps: [{ tool, input: {}, approval_required }] });
  const firstJob = async (run) => (await api(path + "/workflows/" + run.id)).steps[0].id;
  const wait = async (path, done) => {
    let result;
    for (let i = 0; i < 100; i++) {
      result = await api(path);
      if (done(result)) return result;
      if (["failed", "uncertain", "cancelled", "errored"].includes(result.job?.state ?? result.status)) break;
      await delay(100);
    }
    assert.fail(JSON.stringify(result));
  };
  const jobResult = async (id) => (await wait(path + "/jobs/" + id, (view) => view.job.state === "completed")).result;
  const accounts = { personal: [work], shared: [team], archive: [] };
  const runs = async () => (await api(path + "/tools/history", "POST", {})).rows;
  let series, pending, delayed, gate, digest, archive, archiveJob;

  async function checkSavedPlans() {
    const shared = await api(path + "/workflows", "POST", {
      ...plan, run_as: "app", name: "Team archive",
      steps: [
        { tool: "summary", input: { project: "Monday report" } },
        { app_id: "weekly", tool: "record", input: {}, from_previous: { message: "/project" } },
        { tool: "readInbox", input: {} },
        { tool: "gate", input: {} },
      ],
    });
    assert.deepEqual((await impact(work)).schedules, [], "Shared schedules exclude personal accounts");
    assert.deepEqual((await impact(team)).schedules, [], "None of these tools can use the shared board");
    const sharedPath = path + "/schedules/" + shared.id;
    const inspect = await api(sharedPath);
    assert.equal(inspect.plan.run_as, "app");
    assert.equal(inspect.token, undefined);
    assert.equal(inspect.submitted_by, undefined);
    assert.deepEqual(inspect.steps.map(step => step.public_origins), [["https://docs.example.com"], [], [], []]);
    assert.deepEqual(inspect.steps.map(step => step.personal_accounts_excluded), [false, false, true, false]);
    assert.deepEqual(inspect.steps[2].account_slots, []);
    assert.deepEqual(inspect.plan.steps[0].input, { project: "Monday report" });
    assert.equal(inspect.plan.steps[1].from_previous.message, "/project");
    assert.ok(!JSON.stringify(inspect).includes(home));
    await page.goto(origin + "/apps?app=" + app + "&view=runs&schedule=" + shared.id);
    const sharedRow = page.locator("#schedule-" + shared.id);
    await sharedRow.getByText("View plan", {exact: true}).click();
    await sharedRow.getByText("Monday report", {exact: true}).waitFor();
    assert.match(await sharedRow.innerText(), /Shared.*your access/i);
    assert.equal(await sharedRow.getByText("https://docs.example.com", { exact: true }).count(), 1);
    assert.equal(await sharedRow.getByText(/can’t use personal accounts/).count(), 1);
    assert.match(await sharedRow.innerText(), /message.*uses.*project.*step 1/);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
    if (evidence) await sharedRow.screenshot({path: evidence + "/team-plan.png"});
    await api(sharedPath, "DELETE");
    await api(sharedPath, "GET", undefined, 404);
    assert.deepEqual(await runs(), []);
    console.log("PASS stored plan shows exact values, result mappings, per-step destinations and ownership without triggering work.");

    const declared = page.locator("#declared-schedules");
    for (const [mode, label] of [["automatic","Runs without asking for approval"],["browser","Browser approvals"]]) {
      await declared.getByRole("button", {name:"Review schedule"}).click();
      await declared.getByLabel("Approval mode for checkin").selectOption(mode);
      await declared.getByRole("button", {name:"Enable schedule"}).click();
      await declared.getByText(label, {exact:true}).waitFor();
      await page.reload();
      await declared.getByText(label, {exact:true}).waitFor();
      await declared.getByText("View plan", {exact:true}).click();
      await declared.getByText("Team check-in", {exact:true}).waitFor();
      if (evidence) await declared.screenshot({path: evidence + "/declared-" + mode + ".png"});
      await declared.getByRole("button", {name:"Remove schedule settings"}).click();
      await declared.getByRole("button", {name:"Review schedule"}).waitFor();
    }
    console.log("PASS both approval modes and the original input are visible after reloading app schedules.");

    await page.locator("#authored-workflow-filter").selectOption("collect");
    const authored = page.locator("#authored-workflows");
    await authored.getByLabel("Run as").selectOption("app");
    await authored.getByText(/needs your approval will stop the workflow/).waitFor();
    for (const [tool, warns] of [["readInbox", true], ["gate", false], ["report", true]]) {
      await page.goto(origin + "/apps?app=" + app + "&view=tools&tool=" + tool);
      const schedule = page.locator("#schedule-options");
      await schedule.getByText("Schedule this tool", {exact: true}).click();
      const identity = schedule.getByLabel("Run as");
      const warning = schedule.getByText(/can’t use personal accounts/);
      assert.equal(await identity.inputValue(), "personal");
      assert.equal(await warning.count(), 0);
      await identity.selectOption("app");
      if (warns) await warning.waitFor();
      else assert.equal(await warning.count(), 0);
      if (tool === "readInbox" && evidence) await schedule.screenshot({path: evidence + "/shared-identity.png"});
      await identity.selectOption("personal");
      assert.equal(await warning.count(), 0);
    }
    console.log("PASS run identity guidance follows the selected tool’s permitted accounts and workflow review model.");
  }

  try {
    await select();
    const local = (
      await client.callTool({
        name: "runtap_request",
        arguments: {
          action: "workflow",
          app: "weekly",
          plan: { ...plan, name: "Local only", steps: [{ tool: "list", input: {} }] },
        },
      })
    ).structuredContent;
    const localSchedule = await api("mcp/requests/" + local.request_id, "POST", { approve: true });
    assert.equal(localSchedule.status, "approved");
    assert.equal((await api("apps/weekly/schedules"))[0].selected_accounts, false);
    await api("apps/weekly/schedules/" + localSchedule.id, "DELETE");
    await assert.rejects(schedule(plan), /Allow this personal account/);
    await select(work);
    const stale = await schedule(plan);
    await review(stale);
    await select(work, home);
    await staleDecision(stale, /Workflow changed/);
    assert.deepEqual(await api(path + "/schedules"), []);
    await checkSavedPlans();
    await select(work);
    const broad = await api(path + "/workflows", "POST", { ...plan, name: "All personal accounts" });
    assert.equal(broad.selected_accounts, false);
    const requestControl = (rule, command) =>
      client.callTool({
        name: "runtap_request",
        arguments: { action: "control", app, schedule: rule.id, command },
      });
    series = await approve(await schedule(plan), "selected-accounts");
    const personal = await impact(home);
    assert.deepEqual(personal.schedules, [
      { app, id: broad.id, name: "All personal accounts", shared: false, pinned: false },
    ]);
    const shared = await impact(team);
    assert.deepEqual(shared.integrations.map(item => [item.app, item.personal, item.shared]), [[app, [], ["board"]]]);
    assert.deepEqual(shared.schedules.map(item => [item.name, item.pinned]).sort(), [
      ["All personal accounts", false], ["Work report", false],
    ]);
    await page.goto(origin + "/accounts");
    await page.route("**/api/accounts/" + work + "/impact", route => route.fulfill({ status: 503 }), { times: 1 });
    await page.getByRole("button", { name: "Replace token for Work", exact: true }).click();
    const preview = page.getByRole("dialog");
    const retry = preview.getByRole("button", { name: "Retry", exact: true });
    await retry.waitFor();
    assert.ok(await preview.getByRole("button", { name: "Replace token", exact: true }).isDisabled());
    await retry.click();
    await preview.getByText("Work report", { exact: true }).waitFor();
    assert.match(await preview.innerText(), /All personal accounts/);
    assert.match(await preview.innerText(), /Pinned/);
    assert.doesNotMatch(await preview.innerText(), /Team|Monday report/);
    assert.ok(await preview.evaluate(dialog => dialog.scrollWidth <= dialog.clientWidth));
    if (evidence) await preview.screenshot({path: evidence + "/replace-token-impact.png"});
    await preview.getByRole("button", { name: "Cancel", exact: true }).click();
    await page.getByRole("button", { name: "Remove account Team", exact: true }).click();
    await preview.getByText("Shared · board", { exact: true }).waitFor();
    assert.match(await preview.innerText(), /everyone who uses/);
    await preview.getByRole("button", { name: "Cancel", exact: true }).click();
    await page.getByRole("button", { name: "Replace token for Personal", exact: true }).click();
    await preview.getByText("All personal accounts", { exact: true }).waitFor();
    assert.doesNotMatch(await preview.innerText(), /Work report|Pinned/);
    await preview.getByLabel("New access token").fill(randomBytes(32).toString("hex"));
    const replaced = page.waitForResponse(response => response.url().endsWith("/accounts/" + home) && response.request().method() === "PUT");
    await preview.getByRole("button", { name: "Replace token", exact: true }).click();
    assert.equal((await replaced).status(), 204);
    await preview.waitFor({ state: "hidden" });
    console.log("PASS account preview distinguishes pinned schedules, shared links and schedules following current accounts.");
    await api(path + "/accounts/archive", "PUT", { account: home });
    const sameScopeRun = await requestControl(series, "run");
    await review(sameScopeRun.structuredContent);
    await api("mcp/requests/" + sameScopeRun.structuredContent.request_id, "POST", { approve: false });
    await api(path + "/accounts/archive", "PUT", { unlink: home });
    await select(work, home);
    await assert.rejects(requestControl(broad, "run"), /all linked personal accounts/);
    await api(path + "/schedules/" + broad.id, "PATCH", { paused: true });
    await assert.rejects(requestControl(broad, "resume"), /all linked personal accounts/);
    await select(work);
    await assert.rejects(requestControl(broad, "resume"), /all linked personal accounts/);
    await api(path + "/schedules/" + broad.id, "DELETE");
    const guarded = await approve(
      await schedule({
        run_as: "personal",
        due_at: Date.now(),
        steps: [
          { tool: "gate", input: {}, approval_required: true },
          { tool: "report", input: {} },
        ],
      }),
    );
    gate = (await api(path + "/workflows/" + guarded.id)).steps;
    assert.equal(gate[0].state, "awaiting_approval");
    assert.ok(!JSON.stringify(gate).includes(work));
    pending = await firstJob(await approve(await once("report", true)));
    delayed = await firstJob(await approve(await once("report", true)));
    const child = await jobResult(await firstJob(await approve(await once("start"))));
    const complete = await wait(path + "/workflow-runs/" + child.id, (run) => run.status === "complete");
    assert.deepEqual(complete.output, accounts);
    const other = await api(path + "/workflow-runs", "POST", { workflow: "other", input: {} });
    assert.ok(other.id);
    const children = await jobResult(await firstJob(await approve(await once("children"))));
    assert.deepEqual(children.ids, [child.id]);
    archive = await connect("Archive", "archive");
    await select(work, archive);
    const oneOff = await once("archive", true);
    archiveJob = await firstJob(await api("mcp/requests/" + oneOff.request_id, "POST", { approve: true }));
    const digestProposal = await schedule({
      ...plan,
      name: "Archive digest",
      due_at: Date.now(),
      steps: [
        { tool: "readInbox", input: {}, approval_required: true },
        { tool: "archive", input: {} },
      ],
    });
    await page.goto(digestProposal.approval_url);
    const proposed = page.locator("ol.steps > li");
    await proposed.nth(1).waitFor();
    assert.match(await proposed.nth(0).innerText(), /Work/);
    assert.doesNotMatch(await proposed.nth(0).innerText(), /Archive/);
    assert.match(await proposed.nth(1).innerText(), /Archive/);
    assert.doesNotMatch(await proposed.nth(1).innerText(), /Work/);
    if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE)
      await page.screenshot({
        path: process.env.RUNTAP_MCP_BROWSER_EVIDENCE + "/selected-steps-review.png",
        fullPage: true,
      });
    await page.getByRole("button", { name: "Approve request", exact: true }).click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    digest = await read(digestProposal);

    const paused = await schedule({
      ...plan, name: "Archive after check", due_at: Date.now(),
      steps: [{ tool: "gate", input: {} }, { tool: "archive", input: {}, approval_required: true }],
    });
    const check = await api("mcp/requests/" + paused.request_id, "POST", { approve: true });
    assert.equal(check.status, "approved");
    const id = (await read(paused)).id;
    const active = (await wait(path + "/schedules", rows =>
      rows.some(row => row.id === id && row.last_state === "awaiting_approval")
    )).find(row => row.id === id);
    assert.deepEqual((await api(path + "/workflows/" + active.last_workflow)).steps.map(s => s.state),
      ["completed", "awaiting_approval"]);
    const detail = (await client.callTool({ name: "runtap_read", arguments: { topic: "schedules", schedule: id } })).structuredContent;
    assert.deepEqual(detail.schedules[0].last_run.steps.map(step => [step.tool, step.state]),
      [[app + ".gate", "completed"], [app + ".archive", "awaiting_approval"]]);
    assert.match(detail.runs_url, new RegExp("schedule=" + id));
    assert.match(detail.next, /pending decision/);
    assert.ok(!JSON.stringify(detail).includes(archive.slice(0, 8)));
    const control = path + "/schedules/" + id;
    await api(control, "PATCH", {paused: true});
    await api(path + "/accounts/archive", "PUT", {unlink: archive});
    await page.goto(origin + "/apps?app=" + app + "&view=runs&schedule=" + id);
    const pausedRow = page.locator("#schedule-" + id);
    await pausedRow.getByRole("button", {name: "Skip this run"}).waitFor();
    assert.match(await pausedRow.innerText(), /Restore the original account link/);
    assert.doesNotMatch(await pausedRow.innerText(), /Earlier steps can still run|Next \d/);
    await api(control, "DELETE");
    await api(path + "/accounts/archive", "PUT", {account: archive});
    console.log("PASS paused automation distinguishes completed work from a blocked current step.");
    await select(work);
    const { schedules } = (await client.callTool({ name: "runtap_read", arguments: { topic: "schedules", app } }))
      .structuredContent;
    const metadata = schedules.find((rule) => rule.id === digest.id);
    assert.ok(metadata);
    assert.ok(!metadata.steps.some((step) => step.accounts || step.selected_accounts));
    assert.ok(!JSON.stringify(metadata).includes(archive.slice(0, 8)));
    const ongoing = (await client.callTool({ name: "runtap_read", arguments: { topic: "schedules" } })).structuredContent;
    assert.ok(ongoing.schedules.some(row => row.id === digest.id));
    assert.ok(!JSON.stringify(ongoing).includes(archive.slice(0, 8)));
    assert.ok(!JSON.stringify(ongoing).includes(work.slice(0, 8)));
    assert.deepEqual(await runs(), []);
    console.log(
      "PASS restricted workspace proposals, stale policy and selected accounts inherited by a child workflow.",
    );
  } finally {
    await client.close();
  }
  await api("oauth/clients/" + client_id, "DELETE");
  const travel = await connect("Travel", "inbox");
  await restart();
  const jobPath = path + "/jobs/" + pending;
  const step = await api(jobPath + "/approval");
  assert.deepEqual(
    step.accounts.map(({ slot, label }) => [slot, label]),
    [
      ["archive", null],
      ["board", "Team"],
      ["inbox", "Work"],
    ],
  );
  await api(jobPath + "/approve", "POST", { token: step.token });
  assert.deepEqual(await jobResult(pending), accounts);
  const control = (command) => call("runtap_request", { action: "control", app, schedule: series.id, command });
  const schedulePath = path + "/schedules/" + series.id;
  const reviewed = (await api(path + "/schedules")).find((rule) => rule.id === digest.id);
  assert.equal(reviewed.last_state, "awaiting_approval");
  assert.deepEqual(
    reviewed.steps.map((step) => step.accounts),
    [
      [{ slot: "inbox", label: "Work", hint: work.slice(0, 8) }],
      [{ slot: "archive", label: "Archive", hint: archive.slice(0, 8) }],
    ],
  );
  assert.equal((await api("automations?id=" + digest.id))[0].issue, "Review required");
  const healthy = await api("apps/weekly/jobs", "POST", {
    tool: "record", input: {message: "Weekly update"}, due_at: Date.now(), approval_required: true,
  });
  const directRule = await api(path + "/workflows", "POST", { ...plan, name: "Dashboard handoff" });
  const directPath = path + "/schedules/" + directRule.id;
  const handoff = await api("apps/weekly/workflows", "POST", {
    ...plan, name: "Weekly handoff", steps: [{ tool: "list", input: {} }, { app_id: app, tool: "report", input: {} }],
  });
  const request = command => call("runtap_request", { action: "control", app: "weekly", schedule: handoff.id, command });
  const pause = await request("pause");
  const runNow = await request("run");
  assert.ok((await impact(work)).schedules.some(item => item.app === "weekly" && item.id === handoff.id));
  const storage = profileDatabase("apps/inbox.sqlite3");
  storage.exec("ALTER TABLE __runtap_builds RENAME COLUMN manifest TO unavailable");
  try {
    assert.deepEqual(await impact(work), {integrations: [], schedules: [], partial: true});
    const stop = async proposal => {
      const { review } = await read(proposal);
      assert.equal(review.control.schedule.id, handoff.id);
      assert.equal(review.control.schedule.version_unavailable, true);
      assert.equal(review.control.execution, undefined);
      assert.ok(review.control.schedule.steps.every(step => !step.accounts));
      await page.goto(proposal.approval_url);
      const panel = page.getByRole("region", { name: "Agent request" });
      await panel.getByRole("heading", { name: "Weekly handoff · Hourly" }).waitFor();
      assert.match(await panel.innerText(), /Version unavailable/);
      assert.doesNotMatch(await panel.innerText(), /Active schedule/);
      await panel.getByRole("button", { name: "Approve request", exact: true }).click();
      await panel.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
      assert.equal((await read(proposal)).status, "approved");
    };
    await api(schedulePath + "/run", "POST", undefined, 409);
    assert.equal((await api(directPath, "PATCH", { paused: true })).paused, true);
    await api(directPath, "DELETE", undefined, 204);
    await api("mcp/requests/" + runNow.request_id, "GET", undefined, 409);
    await api("mcp/requests/" + runNow.request_id, "POST", { approve: false });
    await stop(pause);
    assert.equal((await api("automations?id=" + handoff.id))[0].paused, true);
    await api("apps/weekly/schedules/" + handoff.id, "PATCH", { paused: false }, 409);
    await stop(await request("cancel"));
    assert.deepEqual(await api("automations?id=" + handoff.id), []);
    console.log("PASS a pending pause and a new cancellation remained reviewable during a destination outage.");
    const { jobs } = await api("mcp/pending");
    for (const id of [reviewed.last_job, gate[0].id, delayed]) {
      assert.equal(jobs.find(job => job.id === id).version_unavailable, true);
    }
    assert.ok(jobs.some(job => job.id === healthy.id && !job.version_unavailable));
    await page.goto(origin + "/connection?view=approvals");
    await page.locator("li").filter({hasText: "Archive digest"}).getByText("App unavailable", {exact: true}).waitFor();
    assert.equal(await page.locator('a[href$="run=' + reviewed.last_job + '"]').count(), 0);
    assert.equal(await page.getByRole("link", {name: /inbox[.]/}).count(), 0);
    if (evidence) await page.screenshot({path: evidence + "/selected-outage.png", fullPage: true});
    await page.locator('a[href$="run=' + healthy.id + '"]').click();
    await page.locator("#run-" + healthy.id).getByRole("button", { name: "Review run input" }).click();
    await page.getByText("Weekly update", {exact: true}).first().waitFor();
    await api("apps/weekly/jobs/" + healthy.id, "DELETE");
  } finally {
    storage.exec("ALTER TABLE __runtap_builds RENAME COLUMN unavailable TO manifest");
    storage.close();
  }
  console.log("PASS a damaged integration left the other app's approval actionable.");
  await page.goto(origin + "/connection?view=approvals");
  const waitingJob = page.locator('a[href$="run=' + reviewed.last_job + '"]');
  await waitingJob.waitFor();
  assert.match(await waitingJob.innerText(), /Archive digest.*Step 1 of 2/s);
  if (evidence) await page.screenshot({path: evidence + "/selected-inbox.png", fullPage: true});
  await waitingJob.click();
  const waitingRow = page.locator("#run-" + reviewed.last_job);
  await waitingRow.getByRole("button", { name: "Review run input" }).click();
  await waitingRow.getByText("Prepared input").waitFor();
  assert.match(await waitingRow.innerText(), /Archive digest.*Step 1 of 2/s);
  assert.match(await waitingRow.innerText(), /Cancelling also stops the remaining steps/);
  assert.match(await waitingRow.innerText(), /Work/);
  assert.equal(await waitingRow.getByRole("button", {name: "Approve step", exact: true}).count(), 1);
  assert.equal(await waitingRow.getByRole("button", {name: "Approve run", exact: true}).count(), 0);
  if (evidence) await waitingRow.screenshot({path: evidence + "/selected-decision.png"});
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  const dashboard = origin + "/apps?app=" + app + "&view=runs&schedule=" + digest.id;
  const digestRow = page.locator("#schedule-" + digest.id);
  await page.goto(dashboard);
  await digestRow.getByRole("button", { name: "Review run input" }).waitFor();
  const shown = digestRow.getByRole("list", { name: "Workflow steps" }).locator("li");
  assert.match(await shown.nth(0).innerText(), /Work/);
  assert.match(await shown.nth(1).innerText(), /Archive/);
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  if (evidence) await digestRow.screenshot({ path: evidence + "/selected-steps.png" });
  await digestRow.getByText("View plan", {exact: true}).click();
  const shownPlan = digestRow.locator("ol.steps > li");
  await shownPlan.nth(1).waitFor();
  assert.match(await shownPlan.nth(0).innerText(), /Work/);
  assert.doesNotMatch(await shownPlan.nth(0).innerText(), /Archive|Travel/);
  assert.match(await shownPlan.nth(1).innerText(), /Archive/);
  assert.doesNotMatch(await shownPlan.nth(1).innerText(), /Work|Travel/);
  if (evidence) await digestRow.screenshot({ path: evidence + "/saved-plan.png" });
  const selected = (await api(path + "/schedules")).find((rule) => rule.id === series.id);
  assert.equal(selected.selected_accounts, true);
  assert.ok(!JSON.stringify(selected).includes(work));
  assert.deepEqual(await api(path + "/tools/inspect", "POST", {}), {
    personal: [work, home, travel].sort(),
    archive: [archive],
    shared: [team],
  });
  await page.goto(origin + "/automations");
  await page
    .getByText(/Selected accounts/)
    .first()
    .waitFor();
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  await page.getByText(/Selected accounts · Work, Archive/).waitFor();
  if (evidence) await page.screenshot({ path: evidence + "/selected-automation.png", fullPage: true });
  await page.getByLabel("Find a schedule").fill("Work");
  await page.getByText("Archive digest", { exact: true }).waitFor();
  await page.getByLabel("Find a schedule").fill("");
  await api(schedulePath, "PATCH", { paused: true });
  await approve(await control("resume"));
  const run = await approve(await control("run"));
  assert.deepEqual(await jobResult(run.job), accounts);
  const direct = await api(schedulePath + "/run", "POST");
  assert.deepEqual(await jobResult(direct.id), accounts);
  assert.deepEqual(await runs(), Array(3).fill(accounts));
  console.log(
    "PASS revoked agent, restart, newly linked account, step review, second MCP client and dashboard Run now.",
  );
  const stale = await control("run");
  const delayedPath = path + "/jobs/" + delayed;
  const before = await api(delayedPath + "/approval");
  const gateJob = path + "/jobs/" + gate[0].id;
  const local = await api(gateJob + "/approval");
  assert.deepEqual(local.accounts, []);
  const reviewJob = path + "/jobs/" + reviewed.last_job;
  const changedAccount = async (reason) => {
    const status = (await api("automations?id=" + digest.id))[0];
    assert.equal(status.account_changed, true);
    assert.equal(status.steps[0].accounts[0].current_label, "Work");
    assert.equal(status.steps[0].accounts[0].change, reason);
    assert.equal((await api(reviewJob)).job.account_change, reason);
    assert.equal((await api(path + "/jobs")).find((job) => job.id === delayed).account_change, reason);
    const flow = (await api(path + "/workflows")).find((run) => run.id === reviewed.last_workflow);
    assert.equal(flow.steps[0].account_change, reason);
    assert.equal((await api("mcp/pending")).jobs.find((job) => job.id === delayed).account_change, reason);
    await page.goto(dashboard);
    await digestRow.getByRole("button", { name: "Skip this run" }).waitFor();
    const staleJob = page.locator("#run-" + delayed);
    await staleJob.getByText("Blocked", { exact: true }).waitFor();
    assert.equal(await staleJob.getByRole("button", { name: "Review run input" }).count(), 0);
    const staleActions = page.locator(`#run-${delayed}, #run-${reviewed.last_job}`);
    assert.equal(await staleActions.count(), 2);
    assert.equal(await staleActions.getByText("Blocked", { exact: true }).count(), 2);
    assert.equal(await staleActions.getByRole("button", { name: /^Review/ }).count(), 0);
    await page.goto(origin + "/connection?view=approvals");
    const entry = page.locator(`a[href$="run=${delayed}"]`);
    await entry.getByText("Blocked", { exact: true }).waitFor();
    await entry.click();
    await staleJob.getByText("Blocked", { exact: true }).waitFor();
    await staleJob.getByRole("button", { name: "Cancel run" }).waitFor();
    assert.equal(await staleJob.getByRole("button", { name: /^Review/ }).count(), 0);
    if (evidence) await staleJob.screenshot({ path: evidence + "/selected-" + reason + ".png" });
    const restore = staleJob.getByRole("link", { name: "Relink Work" });
    if (reason === "relink") {
      assert.equal(await restore.count(), 1);
      const account = new URL(await restore.getAttribute("href"), origin);
      assert.equal(account.pathname, "/apps");
      assert.deepEqual(Object.fromEntries(account.searchParams), { app, view: "access", purpose: "inbox" });
    } else {
      assert.equal(await staleJob.getByRole("link", { name: /Relink/ }).count(), 0);
    }
    await page.goto(origin + "/automations");
    await page.getByLabel("Find a schedule").fill("Work");
    await page.getByText("Archive digest", { exact: true }).waitFor();
    await page
      .getByRole("link")
      .filter({ hasText: "Work report" })
      .getByText(/^Next /)
      .waitFor();
    await page.goto(dashboard);
  };
  const removal = page.getByRole("dialog");
  async function reviewUnlinked(slot, label, screenshot = slot) {
    await page.goto(origin + "/apps?app=" + app + "&view=access&purpose=" + slot);
    await page.getByRole("button", { name: "Unlink account " + label, exact: true }).click();
    await page.getByRole("button", { name: "Review saved account" }).click();
    await removal.getByText("No current app links found.").waitFor();
    if (evidence) await removal.screenshot({ path: evidence + "/unlinked-" + screenshot + ".png" });
  }
  await reviewUnlinked("inbox", "Work");
  const affected = await impact(work);
  assert.equal(affected.unlinked, true);
  assert.deepEqual(affected.schedules.map(item => [item.name, item.pinned]).sort(), [
    ["Archive digest", true], ["Work report", true],
  ]);
  assert.equal(affected.pending_runs, true);
  assert.match(await removal.innerText(), /relink/i);
  assert.match(await removal.innerText(), /Archive digest/);
  assert.match(await removal.innerText(), /Work report/);
  await removal.getByRole("button", { name: "Cancel" }).click();
  await changedAccount("relink");
  assert.match((await api(delayedPath + "/approval", "GET", undefined, 409)).error, /Restore the original link/);
  await digestRow.getByText(/Restore the original account link/).waitFor();
  await api(path + "/accounts/inbox", "PUT", { account: work });
  assert.equal((await api(reviewJob)).job.account_change, undefined);
  assert.equal((await api(delayedPath + "/approval")).token, before.token);
  assert.equal((await api("automations?id=" + digest.id))[0].issue, "Review required");
  console.log("PASS unlink and relink restored the exact prior review, stale actions hidden in every entry point.");
  await api(path + "/accounts/inbox", "PUT", { unlink: work });
  await page.goto(dashboard);
  const restore = digestRow.getByRole("link", { name: "Relink Work" });
  await restore.waitFor();
  if (evidence) await digestRow.screenshot({ path: evidence + "/selected-repair.png" });
  await restore.click();
  const picker = page.getByLabel("Add a connected account");
  await picker.getByRole("option", {name: "Work", exact: true}).waitFor({state: "attached"});
  assert.equal(await page.getByLabel("Account purpose").inputValue(), "inbox");
  assert.equal(await picker.inputValue(), "");
  await picker.selectOption({ label: "Work" });
  await page.getByRole("button", { name: "Link account", exact: true }).click();
  await page.getByRole("button", {name:"Unlink account Work"}).waitFor();
  await page.goBack();
  await digestRow.getByRole("button", { name: "Review run input" }).waitFor();
  assert.equal((await api(delayedPath + "/approval")).token, before.token);
  assert.deepEqual(await runs(), Array(3).fill(accounts));
  console.log("PASS the repair link opened the affected purpose, restored the pending review and ran no additional steps.");
  await api("accounts/" + work, "PUT", { token: randomBytes(32).toString("hex") });
  await changedAccount("replace");
  const replacement = await impact(work);
  assert.deepEqual(replacement.schedules, [], "Old pins do not follow the replacement token");
  assert.equal(replacement.pending_runs, undefined);
  const unavailable = (await api("automations?id=" + digest.id))[0];
  assert.equal(unavailable.issue, "Account changed");
  assert.equal(unavailable.account_changed, true);
  assert.equal(unavailable.last_state, "awaiting_approval");
  assert.equal(unavailable.steps[0].accounts[0].label, null);
  assert.equal(unavailable.steps[1].accounts[0].label, "Archive");
  await page.goto(dashboard);
  await digestRow.getByText(/Ask your agent to update this schedule with the current account/).waitFor();
  assert.doesNotMatch(await digestRow.innerText(), /Restore the original account link/);
  await digestRow.getByRole("button", { name: "Skip this run" }).waitFor();
  assert.equal(await digestRow.getByRole("button", { name: "Review run input" }).count(), 0);
  assert.equal(await digestRow.getByRole("button", { name: "Run now" }).count(), 0);
  await digestRow.getByText("Blocked", { exact: true }).waitFor();
  const saved = await api(path + "/schedules/" + digest.id);
  assert.deepEqual(Object.keys(saved).sort(), ["plan", "plan_json"]);
  assert.deepEqual(saved.plan.steps.map(step => step.tool), ["readInbox", "archive"]);
  await digestRow.getByText("View plan", { exact: true }).click();
  await digestRow.getByRole("button", { name: "Copy saved plan" }).waitFor();
  assert.equal(await shownPlan.count(), 2);
  assert.doesNotMatch(await shownPlan.nth(0).innerText(), /Work|Travel/);
  if (evidence) await digestRow.screenshot({ path: evidence + "/selected-steps-changed.png" });
  await digestRow.getByRole("button", { name: "Cancel schedule" }).click();
  await digestRow.getByRole("button", { name: "Confirm cancellation" }).click();
  await digestRow.waitFor({ state: "hidden" });
  assert.deepEqual(await api("automations?id=" + digest.id), []);
  assert.equal((await api(path + "/jobs/" + reviewed.last_job)).job.state, "cancelled");
  console.log(
    "PASS owner can identify each step after restart. Waiting approval flags replacement instead of offering a stale action.",
  );
  const blocked = await api(delayedPath + "/approval", "GET", undefined, 409);
  assert.match(blocked.error, /request a new run/);
  assert.doesNotMatch(blocked.error, /Restore the original link/);
  assert.deepEqual(await api(delayedPath + "/approve", "POST", { token: before.token }, 409), blocked);
  assert.equal((await api(path + "/jobs/" + gate[1].id)).job.account_change, "replace");
  await page.goto(origin + "/apps?app=" + app + "&view=runs&run=" + gate[0].id);
  const gateRow = page.locator("#run-" + gate[0].id);
  await gateRow.getByRole("button", { name: "Review run input" }).click();
  await gateRow.getByText("Prepared input").waitFor();
  assert.match(await gateRow.innerText(), /Step 1 of 2/);
  assert.match(await gateRow.innerText(), /A later step.*report.*needs a new approval/);
  assert.match(await gateRow.innerText(), /This step can still run/);
  if (evidence) await gateRow.screenshot({path: evidence + "/later-step.png"});
  await api(gateJob + "/approve", "POST", { token: local.token });
  assert.deepEqual(await jobResult(gate[0].id), { ready: true });
  const stopped = await wait(path + "/jobs/" + gate[1].id, (view) => view.job.state === "failed");
  assert.equal(stopped.failure, "access_denied");
  assert.equal(stopped.job.dispatched_at, null);
  console.log("PASS local gate uses no accounts. Unattended next step stops before dispatch when Work changes.");
  await staleDecision(stale, /reviewed personal account changed/);
  const controlError = (await api(schedulePath + "/run", "POST", undefined, 409)).error;
  assert.match(controlError, /if the credential is unchanged/);
  assert.match(controlError, /Otherwise request fresh approval/);
  await api(schedulePath, "PATCH", { paused: true });
  await api(schedulePath, "PATCH", { paused: false }, 409);
  await api(path + "/accounts/inbox", "PUT", { unlink: work });
  await api(schedulePath, "PATCH", { paused: false }, 409);
  await api(schedulePath, "DELETE");
  assert.deepEqual(await runs(), Array(3).fill(accounts));
  console.log(
    "PASS token replacement and unlink stop unreviewed account substitution while pause and cancel remain available.",
  );
  const pendingPath = path + "/jobs/" + archiveJob;
  const original = await api(pendingPath + "/approval");
  await reviewUnlinked("archive", "Archive");
  const oneOffImpact = await impact(archive);
  assert.deepEqual(oneOffImpact.schedules, []);
  assert.equal(oneOffImpact.pending_runs, true);
  assert.equal((await api(pendingPath)).job.account_change, "relink");
  assert.match(await removal.innerText(), /pending run/i);
  assert.match(await removal.innerText(), /new review/i);
  await removal.getByRole("button", { name: "Remove account", exact: true }).click();
  await removal.waitFor({ state: "hidden" });
  assert.equal((await api(pendingPath)).job.account_change, "replace");
  const recreated = await connect("Archive", "archive");
  assert.equal((await impact(recreated)).pending_runs, undefined);
  assert.match((await api(pendingPath + "/approve", "POST", { token: original.token }, 409)).error, /request a new run/);
  console.log("PASS last unlink warns about pinned schedules and one-off runs. Recreating the account cannot restore a review.");

  const queued = await api(path + "/jobs", "POST", {
    tool: "report", input: {}, run_as: "personal", due_at: Date.now() + 3_600_000, approval_required: true,
  });
  const queuedPath = path + "/jobs/" + queued.id;
  assert.equal(queued.state, "awaiting_approval");
  assert.equal((await impact(recreated)).pending_runs, undefined);
  await page.goto(origin + "/apps?app=" + app + "&view=runs&run=" + queued.id);
  const queuedRow = page.locator("#run-" + queued.id);
  await queuedRow.getByRole("button", { name: "Review run input" }).click();
  await queuedRow.getByRole("button", { name: "Approve run" }).waitFor();
  assert.match(await queuedRow.innerText(), /Archive/);
  if (evidence) await queuedRow.screenshot({ path: evidence + "/one-time-review.png" });
  await queuedRow.getByRole("button", { name: "Approve run" }).click();
  await wait(queuedPath, ({ job }) => job.state === "pending");
  await reviewUnlinked("archive", "Archive", "approved-run");
  assert.equal((await impact(recreated)).pending_runs, true);
  assert.match(await removal.innerText(), /pending run/i);
  await removal.getByRole("button", { name: "Cancel" }).click();
  await api(queuedPath, "DELETE", undefined, 204);
  assert.equal((await impact(recreated)).pending_runs, undefined);
  assert.deepEqual(await runs(), Array(3).fill(accounts));
  console.log("PASS a one-time personal write pins its accounts only after approval and releases them on cancellation.");
}
