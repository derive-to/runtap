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
  workflows:{report:workflow({input},async({step})=>step.do("read",read))},
  tools:{
    read:{readOnly:true,input,run:read},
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

async function checkResultPolicy(api, authorize, work, home) {
  const app = sourceApp;
  const { client, select } = await authorize("Mailbox reader", {
    app_tools: [{ app, mode: "all" }], permissions: { schedule: true, read: true },
  }, { app, account: work });
  const call = async (name, args = {}) => {
    const reply = await client.callTool({ name, arguments: args });
    assert.ok(!reply.isError);
    return reply.structuredContent;
  };
  try {
    const { run } = await call("__runtap.schedule", { tool: app + ".read", due_at: Date.now() + 1000 });
    const report = await call(app + ".report");
    const lookup = (tool) => call(app + "." + tool, { run: report.id });
    await waitFor(api, "apps/" + app + "/workflow-runs/" + report.id, (row) => row.status === "complete");
    await waitFor(api, "apps/" + app + "/jobs/" + run.id, (row) => row.job.state === "completed");
    const status = () => call("__runtap.run", { id: run.id });
    assert.deepEqual((await status()).result, { text: work });
    assert.deepEqual((await lookup("lookup")).output, { text: work });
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

async function checkLineage({ api, authorize }, owner, subject) {
  const app = sourceApp;
  const connect = async (label) => {
    const { id } = await api("accounts", "POST", { origin: service, label, token: randomBytes(32).toString("hex") });
    await api("apps/" + app + "/accounts/inbox", "PUT", { account: id });
    return id;
  };
  const work = await connect("Work");
  const home = await connect("Personal");
  await checkResultPolicy(api, authorize, work, home);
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
    const wake = Date.now() + 20000;
    const first = (await use("start", { key: "first", wake })).result.id;
    const second = (await use("start", { key: "second", wake })).result.id;
    await waitFor(api, runs + "/" + first, (row) => row.status === "waiting");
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

export async function authoredChildren({ browser, page, origin }) {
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
    await checkLineage(session, owner, invite.id);
    await checkResultAccess(session);
  } finally {
    await member.close();
  }
}
