import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { setTimeout as delay } from "node:timers/promises";
import { dashboardSession } from "./dashboard.mjs";

const sourceApp = "mailroom";
const targetApp = "reporting";
const service = "https://runtap-lineage.invalid";
const source = `import {defineApp,workflow} from "@runtap/sdk";
const input={type:"object"};
const read=async({accounts})=>({text:(await accounts("inbox"))[0].id});
export default defineApp({
  accounts:{inbox:{origin:'${service}',scope:"personal",many:true}},
  workflows:{
    report:workflow({input},async({step},args)=>{
      if(args.wake) await step.sleepUntil("wait",args.wake);
      return step.do("read",read);
    }),
    daily:workflow({input},async({step})=>step.runMutation("save","publish",{}))
  },
  tools:{
    read:{readOnly:true,input,run:read},
    daily:{input,run:({workflows})=>workflows.start({workflow:"daily",input:{},key:"daily"})},
    publish:{input,approval:true,run:()=>({saved:true})},
    report:{input,run:({workflows})=>workflows.start({workflow:"report",input:{},key:"summary"})},
    lookup:{readOnly:true,input,run:({workflows},args)=>workflows.get(args)},
    children:{readOnly:true,input,run:({workflows})=>workflows.list()},
    stop:{input,run:({workflows},args)=>workflows.terminate(args)}
  }
})`;
const target = `import {defineApp,workflow} from "@runtap/sdk";
const body={type:"object"};
export default defineApp({
  migrations:["CREATE TABLE reports (text TEXT NOT NULL)"],
  workflows:{
    preview:workflow({input:body},async()=>({text:"Finished report"})),
    archive:workflow({input:body},async({step},input)=>{
      await step.sleepUntil("wait",input.wake);
      return step.runMutation("save","record",input);
    })
  },
  tools:{
    start:{input:body,run:({workflows},input)=>workflows.start({workflow:"archive",input,key:input.key})},
    preview:{input:body,run:({workflows})=>workflows.start({workflow:"preview",input:{},key:"preview"})},
    record:{input:body,run:async({sql},input)=>{await sql.execute("INSERT INTO reports VALUES (?)",[input.text]);return input}},
    children:{input:body,readOnly:true,run:async({workflows})=>({ids:(await workflows.list()).items.map(run=>run.id)})},
    lookup:{input:body,readOnly:true,run:({workflows},input)=>workflows.get({run:input.run})},
    stop:{input:body,run:({workflows},input)=>workflows.terminate({run:input.run})},
    counts:{input:body,readOnly:true,run:async({sql})=>(await sql.query("SELECT COUNT(*) AS n FROM reports"))[0]}
  }
})`;
const path = "apps/" + targetApp;
const runs = path + "/workflow-runs";

async function waitFor(api, path, done) {
  let row;
  for (let i = 0; i < 120; i++) {
    row = await api(path);
    if (done(row)) return row;
    await delay(100);
  }
  assert.fail(path + " did not settle: " + JSON.stringify(row));
}

async function checkResultAccess({ api, authorize }) {
  for (const [schedule, read] of [[true, false], [true, true], [false, true]]) {
    const { client } = await authorize("Reporter " + schedule + " " + read, {
      app_tools: [{ app: targetApp, mode: "all" }],
      permissions: { schedule, read },
    });
    try {
      const invoke = async (tool, args = {}) => {
        const reply = await client.callTool({ name: targetApp + "." + tool, arguments: args });
        assert.ok(!reply.isError);
        return reply.structuredContent;
      };
      if (!schedule) {
        await assert.rejects(invoke("preview"), /request access/);
        continue;
      }
      const first = await invoke("preview");
      const input = { run: first.id };
      const stored = await waitFor(api, runs + "/" + first.id, (row) => row.status === "complete");
      assert.deepEqual(stored.output, { text: "Finished report" });
      for (const result of [await invoke("preview"), await invoke("stop", input)]) {
        assert.equal(result.id, first.id);
        assert.equal(result.status, "complete");
        if (read) assert.deepEqual(result.output, stored.output);
        else assert.deepEqual(Object.keys(result).sort(), ["app", "created_at", "id", "status", "version", "workflow"]);
      }
      if (read) {
        assert.deepEqual((await invoke("lookup", input)).output, stored.output);
        assert.deepEqual((await invoke("children")).ids, [first.id]);
      } else {
        await assert.rejects(invoke("lookup", input), /request access/);
        await assert.rejects(invoke("children"), /request access/);
      }
    } finally {
      await client.close();
    }
  }
  console.log("PASS SDK controls honor separate scheduling and run-read grants on lookup, list, replay and termination.");
}

async function checkResultPolicy({ api, authorize, owner, page }, work, home) {
  const app = sourceApp;
  const { client, client_id, select } = await authorize("Mailbox reader", {
    app_tools: [{ app, mode: "all" }], permissions: { schedule: true, read: true },
  }, { app, account: work });
  const call = async (name, args = {}) => {
    const reply = await client.callTool({ name, arguments: args });
    assert.ok(!reply.isError);
    return reply.structuredContent;
  };
  try {
    const { run } = await call("__runtap.schedule", { tool: app + ".read", due_at: Date.now() + 1000 });
    const review = await call("__runtap.schedule", {
      tool: app + ".read", due_at: Date.now() + 60_000, approval_required: true,
    });
    const job = "apps/" + app + "/jobs/" + review.run.id;
    await owner(job + "/approval", "GET", undefined, 404);
    const grant = (await api("mcp/grants")).find(item => item.client_id === client_id);
    await page.goto(review.approval_url);
    const row = page.locator("#run-" + review.run.id);
    await row.getByRole("button", { name: "Review run input" }).click();
    await row.getByRole("button", { name: "Approve run" }).waitFor();
    const details = await row.innerText();
    assert.ok(details.includes("Mailbox reader · " + grant.id.slice(0, 12)), details);
    assert.ok(details.includes("Work") && details.includes(service), details);
    await api(job, "DELETE");
    console.log("PASS Only the member sees the requesting agent, grant, account and destination on the scheduled review.");
    const daily = await call(app + ".daily");
    const path = "apps/" + app + "/workflow-runs/" + daily.id;
    const pending = await waitFor(api, path, row => row.review);
    for (const id of [daily.id, pending.review.id]) {
      await assert.rejects(call("__runtap.run", { id }), /Run unavailable for this grant/);
    }
    await api(path, "DELETE");
    const report = await call(app + ".report");
    const lookup = (tool) => call(app + "." + tool, { run: report.id });
    await waitFor(api, "apps/" + app + "/workflow-runs/" + report.id, (row) => row.status === "complete");
    await waitFor(api, "apps/" + app + "/jobs/" + run.id, (row) => row.job.state === "completed");
    const status = () => call("__runtap.run", { id: run.id });
    assert.deepEqual((await status()).result, { text: work });
    assert.deepEqual((await lookup("lookup")).output, { text: work });
    await assert.rejects(call("__runtap.run", { id: report.id }), /Run unavailable for this grant/);
    console.log("PASS Scheduled status excludes workflow IDs, step reviews and workflow results even when tool names match.");
    await select(home);
    assert.deepEqual(await call(app + ".read"), { text: home });
    await assert.rejects(status(), /Run unavailable for this grant/);
    await assert.rejects(lookup("lookup"), /request access/);
    await assert.rejects(lookup("stop"), /request access/);
    await assert.rejects(call(app + ".report"), /request access/);
    assert.deepEqual((await call(app + ".children")).items, []);
    await select();
    await assert.rejects(call(app + ".report"), /request access/);
    await select(work);
    assert.deepEqual((await status()).result, { text: work });
    assert.deepEqual((await lookup("lookup")).output, { text: work });
    console.log("PASS Narrowing personal accounts hides old results. Reauthorizing that account restores access.");
  } finally {
    await client.close();
  }
}

async function reviewPersonalWorkflow({ api, page, origin, owner }, work) {
  const base = "apps/" + sourceApp;
  const direct = await api(base + "/workflow-runs", "POST", { workflow: "daily", input: {} });
  const path = base + "/workflow-runs/" + direct.id;
  const { review } = await waitFor(api, path, row => row.review);
  const action = base + "/jobs/" + review.id + "/approval";
  const original = await api(action);
  assert.deepEqual(original.accounts.map(account => account.label), ["Work"]);
  await page.goto(origin + "/apps?app=" + sourceApp + "&view=access");
  await page.getByRole("button", { name: "Unlink account Work", exact: true }).click();
  await page.getByRole("button", { name: "Review saved account" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByText("No current app links found.").waitFor();
  if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE) {
    await dialog.screenshot({ path: process.env.RUNTAP_MCP_BROWSER_EVIDENCE + "/unlinked-workflow.png" });
  }
  assert.match((await api(action, "GET", undefined, 409)).error, /Restore the original account/);
  const impact = "accounts/" + work + "/impact";
  assert.equal((await api(impact)).pending_runs, true);
  assert.match(await dialog.innerText(), /pending run/i);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await api(base + "/accounts/inbox", "PUT", { account: work });
  assert.equal((await api(action)).token, original.token);
  await api(path, "DELETE");
  assert.equal((await api(impact)).pending_runs, undefined);
  console.log("PASS a personal workflow waiting for step approval warns on unlink and recovers its original review on relink.");

  const delayed = await api(base + "/workflow-runs", "POST", { workflow: "report", input: { wake: Date.now() + 7000 } });
  const report = base + "/workflow-runs/" + delayed.id;
  await waitFor(api, report, row => row.status === "waiting");
  const files = await owner(base + "/source");
  files.files[0].base64 = Buffer.from(source.replace("saved:true", "published:true")).toString("base64");
  const next = await owner(base + "/source", "PUT", files);
  const activation = await owner(base + "/deploy", "POST", next);
  if (activation.review) await owner(base + "/activation-review", "POST", { token: activation.review.token });
  const pending = await api(impact);
  const finished = await waitFor(api, report, row => row.status === "complete");
  assert.equal(finished.output.text, work);
  assert.equal(pending.pending_runs, true, "The original workflow runs after a compatible deployment");
  assert.equal((await api(impact)).pending_runs, undefined);
  console.log("PASS a waiting workflow still needs its original account across compatible deployments, until it completes.");
}

async function checkLineage(session, subject) {
  const { api, authorize, owner } = session;
  const app = sourceApp;
  const connect = async (label) => {
    const { id } = await api("accounts", "POST", { origin: service, label, token: randomBytes(32).toString("hex") });
    await api("apps/" + app + "/accounts/inbox", "PUT", { account: id });
    return id;
  };
  const work = await connect("Work");
  await reviewPersonalWorkflow(session, work);
  const home = await connect("Personal");
  const { client, select } = await authorize("Report agent", { workspace: true }, { app, account: work });
  const use = async (tool, input = {}) => {
    const plan = {
      run_as: "personal", due_at: Date.now(),
      steps: [{ tool: "read", input: {} }, { app_id: targetApp, tool, input, from_previous: { text: "/text" } }],
    };
    const proposal = await client.callTool({ name: "runtap_request", arguments: { action: "workflow", app, plan } });
    const receipt = await api("mcp/requests/" + proposal.structuredContent.request_id, "POST", { approve: true });
    assert.equal(receipt.status, "approved");
    const run = await waitFor(api, "apps/" + app + "/workflows/" + receipt.id,
      (row) => ["completed", "failed"].includes(row.state));
    const job = await api(path + "/jobs/" + run.steps[1].id);
    assert.equal(job.job.state, run.state);
    return job;
  };
  try {
    await checkResultPolicy(session, work, home);
    const wake = Date.now() + 20000;
    const first = (await use("start", { key: "first", wake })).result.id;
    const second = (await use("start", { key: "second", wake })).result.id;
    for (const id of [first, second]) {
      const row = await waitFor(api, runs + "/" + id, row => row.status === "waiting");
      assert.equal(row.step, "wait");
    }
    assert.deepEqual((await use("children")).result.ids.sort(), [first, second].sort());
    await select(home);
    assert.deepEqual((await use("children")).result.ids, []);
    assert.equal((await use("lookup", { run: first })).job.state, "failed");
    assert.equal((await use("stop", { run: second })).job.state, "failed");
    assert.equal((await api(runs + "/" + second)).status, "waiting");
    const membership = "apps/" + app + "/members/" + subject;
    await owner(membership, "PUT", { role: null });
    await api(runs + "/" + first, "GET", undefined, 404);
    assert.deepEqual((await api(runs)).items, []);
    await api(path + "/tools/lookup", "POST", { run: first }, 404);
    await delay(Math.max(0, wake - Date.now()) + 2000);
    assert.equal((await owner(path + "/tools/counts", "POST", {})).n, 0);
    await owner(membership, "PUT", { role: "user" });
    for (const id of [first, second]) {
      const row = await api(runs + "/" + id);
      assert.equal(row.status, "errored");
      assert.match(row.error, /access denied/);
    }
    console.log("PASS Child workflows retain upstream account selection. Revoking source access hides runs and blocks delayed writes.");
  } finally {
    await client.close();
  }
}

export async function authoredChildren({ browser, page, origin, profileDatabase }) {
  const { api: owner } = dashboardSession(page, origin);
  const invite = await owner("members", "POST", { label: "Mira" });
  const member = await browser.newPage();
  try {
    await member.goto(invite.link);
    for (const name of ["Accept invitation", "Continue to sign in", "Sign in"]) {
      await member.getByRole("button", { name, exact: true }).click();
    }
    await member.getByRole("link", { name: "Apps", exact: true }).first().waitFor();
    for (const [id, code] of [[sourceApp, source], [targetApp, target]]) {
      await owner("apps", "POST", { id });
      const base = "apps/" + id;
      const saved = await owner(base + "/source", "PUT", {
        files: [{ path: "app.ts", base64: Buffer.from(code).toString("base64") }],
      });
      await owner(base + "/deploy", "POST", saved);
      await owner(base + "/members/" + invite.id, "PUT", { role: "user" });
    }
    const session = dashboardSession(member, origin);
    await checkLineage({ ...session, owner, page: member, origin }, invite.id);
    await checkResultAccess(session);
    await blockedChild(member, { ...session, owner, subject: invite.id }, origin, profileDatabase);
  } finally {
    await member.close();
  }
}

async function blockedChild(page, { api, authorize, owner, subject }, origin, profileDatabase) {
  const app = "outgoing";
  const base = "apps/" + app;
  const code = `import {defineApp,workflow} from "@runtap/sdk";
    const input={type:"object"};
    export default defineApp({
      accounts:{work:{origin:'${service}',scope:"personal"}},
      workflows:{
        send:workflow({input},async({step})=>step.runMutation("save","deliver",{})),
        draft:workflow({input},async({step})=>step.runMutation("save","stage",{}))
      },
      tools:{
        start:{input,run:({workflows})=>workflows.start({workflow:"send",input:{},key:"mail"})},
        draft:{input,run:({workflows})=>workflows.start({workflow:"draft",input:{},key:"draft"})},
        stage:{input,approval:true,network:{},run:()=>({saved:true})},
        deliver:{input,approval:true,run:()=>({saved:true})},
        read:{input,readOnly:true,run:()=>({ok:true})},
        gate:{input,readOnly:true,network:{},run:()=>({ok:true})}
      }
    })`;
  await api("apps", "POST", { id: app });
  const revision = await api(base + "/source", "PUT", {
    files: [{ path: "app.ts", base64: Buffer.from(code).toString("base64") }],
  });
  await api(base + "/deploy", "POST", revision);
  const token = () => randomBytes(32).toString("hex");
  const { id } = await api("accounts", "POST", { origin: service, label: "Work", token: token() });
  await api(base + "/accounts/work", "PUT", { account: id });
  const { client } = await authorize("Draft agent", { workspace: true }, { app, account: id });
  try {
    const impact = "accounts/" + id + "/impact";
    const draft = await client.callTool({ name: "runtap_request", arguments: {
      action: "workflow", app, plan: { run_as: "personal", due_at: Date.now(), steps: [{ tool: "draft", input: {} }] },
    } });
    const start = await api("mcp/requests/" + draft.structuredContent.request_id, "POST", { approve: true });
    const started = await waitFor(api, base + "/workflows/" + start.id, row => row.steps[0].state === "completed");
    const receipt = await api(base + "/jobs/" + started.steps[0].id);
    const childPath = base + "/workflow-runs/" + receipt.result.id;
    const waiting = await waitFor(api, childPath, row => row.review);
    const stage = base + "/jobs/" + waiting.review.id;
    const local = await api(stage + "/approval");
    assert.deepEqual(local.accounts, []);
    const jobs = profileDatabase("jobs.sqlite");
    try {
      const delay = jobs.prepare("UPDATE scheduled_jobs SET due_at=? WHERE id=? AND state='awaiting_approval'");
      assert.equal(delay.run(Date.now() + 3600000, receipt.result.id).changes, 1);
    } finally { jobs.close(); }
    assert.equal((await api(impact)).pending_runs, true);
    await api(stage + "/approve", "POST", { token: local.token }, 204);
    assert.equal((await api(impact)).pending_runs, true, "A local step still needs the workflow's selected account");
    await api(childPath, "DELETE");
    assert.equal((await api(impact)).pending_runs, undefined);
    console.log("PASS approving a local step keeps the workflow's selected account in the removal review.");
    const plan = {
      run_as: "personal",
      due_at: Date.now(),
      steps: [
        { tool: "start", input: {} },
        { tool: "gate", input: {}, approval_required: true },
        { tool: "read", input: {} },
        { app_id: targetApp, tool: "counts", input: {} },
      ],
    };
    const request = await client.callTool({ name: "runtap_request", arguments: { action: "workflow", app, plan } });
    const approved = await api("mcp/requests/" + request.structuredContent.request_id, "POST", { approve: true });
    const route = base + "/workflows/" + approved.id;
    const flow = await waitFor(api, route, (row) => row.steps[0].state === "completed");
    const child = (await api(base + "/jobs/" + flow.steps[0].id)).result;
    const path = base + "/workflow-runs/" + child.id;
    const { review } = await waitFor(api, path, (row) => row.review);
    const action = base + "/jobs/" + review.id;
    assert.notEqual(review.id, child.id);
    const decision = await api(action + "/approval");
    const destination = "apps/" + targetApp + "/members/" + subject;
    await owner(impact, "GET", undefined, 404);
    assert.equal((await api(impact)).pending_runs, true);
    await owner(destination, "PUT", { role: null });
    assert.equal((await api(impact)).pending_runs, undefined);
    await owner(destination, "PUT", { role: "user" });
    assert.equal((await api(impact)).pending_runs, true);
    console.log("PASS account impact hides pending steps and child reviews when a destination becomes inaccessible.");
    const gate = flow.steps[1].id;
    const inspect = () => api(base + "/jobs/" + gate + "/approval");
    const ready = await inspect();
    assert.equal(ready.blocked_step, undefined);
    const storage = profileDatabase("apps/" + targetApp + ".sqlite3");
    storage.exec("ALTER TABLE __runtap_builds RENAME COLUMN manifest TO unavailable");
    try {
      const current = await inspect();
      assert.equal(current.token, ready.token);
      assert.deepEqual(current.blocked_step, { app: targetApp, tool: "counts", version_unavailable: true });
      await page.goto(origin + "/apps?app=" + app + "&view=runs&run=" + gate);
      const row = page.locator("#run-" + gate);
      await row.getByRole("button", { name: "Review run input" }).click();
      await row.getByRole("button", { name: "Approve step" }).waitFor();
      assert.match(await row.innerText(), /reporting\.counts.*unavailable.*This step can still run/s);
    } finally {
      storage.exec("ALTER TABLE __runtap_builds RENAME COLUMN unavailable TO manifest");
      storage.close();
    }
    assert.equal((await inspect()).blocked_step, undefined);
    console.log("PASS a healthy step stays reviewable when a later app with no accounts is unavailable.");
    await api("accounts/" + id, "PUT", { token: token() });
    assert.equal((await api(impact)).pending_runs, undefined);
    const inbox = (await api("mcp/pending")).jobs.find((job) => job.id === review.id);
    assert.equal(inbox.account_change, "replace");
    const steps = (await api(route)).steps;
    assert.equal(steps[0].account_change, undefined);
    assert.equal(steps[1].account_change, undefined);
    assert.equal(steps[2].state, "pending");
    assert.equal(steps[2].account_change, "replace");
    assert.equal((await api(path)).review.account_change, "replace");
    assert.equal((await api(base + "/workflow-runs")).items[0].review.account_change, "replace");
    const rejected = await api(action + "/approval", "GET", undefined, 409);
    assert.match(rejected.error, /Check completed steps/);
    assert.doesNotMatch(rejected.error, /Restore/);
    assert.deepEqual(await api(action + "/approve", "POST", { token: decision.token }, 409), rejected);
    await page.goto(origin + "/connection?view=approvals");
    await page
      .locator('a[href$="run=workflow-' + child.id + '"]')
      .getByText("Blocked", { exact: true })
      .click();
    const card = page.locator("#authored-workflows");
    await card.getByRole("button", { name: "Terminate run" }).waitFor();
    assert.equal(await card.getByRole("button", { name: "Approve step" }).count(), 0);
    if (process.env.RUNTAP_MCP_BROWSER_EVIDENCE) {
      await card.screenshot({ path: process.env.RUNTAP_MCP_BROWSER_EVIDENCE + "/blocked-child.png" });
    }
    await card.getByRole("button", { name: "Terminate run" }).click();
    await waitFor(api, path, (row) => row.status === "terminated");
    assert.equal((await api("mcp/pending")).jobs.some((job) => job.id === review.id), false);
    await api(route, "DELETE");
    console.log("PASS Replaced credentials flag only future affected steps and the authored child review.");
  } finally {
    await client.close();
  }
  await programWorkflow({ api, authorize }, app, id);
}

async function programWorkflow({ api, authorize }, app, primary) {
  const base = "apps/" + app;
  const { id } = await api("accounts", "POST", {
    origin: service, label: "Dispatch", token: randomBytes(32).toString("hex"),
  });
  await api(base + "/accounts/work", "PUT", { add: id, expected_link: primary });
  const { client, select } = await authorize("Dispatch agent", {
    app_tools: [{ app, mode: "all" }], permissions: { schedule: true, read: true },
  }, { app, account: primary });
  try {
    await select(primary, id);
    const tool = app + ".start";
    const reply = await client.callTool({ name: "__runtap.execute", arguments: {
      tools: [tool], code: `return await tools.call("${tool}", {}, "${id}");`,
    } });
    assert.equal(reply.structuredContent?.status, "completed", JSON.stringify(reply.content));
    const path = base + "/workflow-runs/" + reply.structuredContent.result.id;
    const pending = await waitFor(api, path, row => row.review || row.status === "errored");
    assert.ok(pending.review, JSON.stringify(pending));
    const action = base + "/jobs/" + pending.review.id;
    const { accounts, token } = await api(action + "/approval");
    assert.deepEqual(accounts.map(account => account.label), ["Dispatch"]);
    await select(primary);
    await api(action + "/approve", "POST", { token }, 409);
    assert.equal((await api(path)).review.id, pending.review.id);
    await select(primary, id);
    await api(action + "/approve", "POST", { token }, 204);
    const finished = await waitFor(api, path, row => row.status === "complete");
    assert.deepEqual(finished.output, { saved: true });
    console.log("PASS A program's workflow kept the chosen account through step approval and stopped while the connection excluded it.");
  } finally {
    await client.close();
  }
}
