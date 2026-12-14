import assert from "node:assert/strict";
import { join } from "node:path";

export async function maintainApp({ call, connect, context, evidence, workspace }) {
  const page = await context.newPage();
  const app = "teamlog";
  const request = (action, data) => call("runtap_request", { action, app, ...data });
  async function approve(client, proposal, name, expectedApp = app) {
    await page.goto(proposal.approval_url);
    const button = page.getByRole("button", { name: "Approve request" });
    await button.waitFor();
    if (["workflow", "workflow-only", "pause", "cancel"].includes(name)) {
      await page.getByRole("heading", { name: /Monday team check-in/ }).waitFor();
    }
    assert.ok((await page.locator("body").innerText()).includes(expectedApp));
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    if (evidence) await page.screenshot({path:join(evidence, name + ".png"), fullPage:true});
    await button.press("Enter");
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const receipt = await client("runtap_status", { request_id: proposal.request_id });
    assert.equal(receipt.status, "approved");
    return receipt;
  }

  const {sections} = await call("runtap_read", {topic:"sdk"});
  assert.ok(sections.includes("Durable workflows"));
  const workflowGuide = await call("runtap_read", {topic:"sdk", section:"Durable workflows"});
  assert.match(workflowGuide.text, /ctx.workflows.start/);
  const { files } = await call("runtap_read", { topic: "starter" });
  files["app.ts"] = files["app.ts"].replace("  tools: {", '  skills: { recent: { instructions: "Show recent notes.", tools: ["list"] } }, tools: {');
  const tools = ["record","list"];
  const checked = await call("runtap_read", { topic:"check", files, tests:[
    {tool:"record",input:{message:"test only"}}, {tool:"list",input:{}},
  ] });
  assert.equal(checked.valid, true);
  assert.equal(checked.results[1].output.notes[0].message, "test only");
  const initial = await request("deploy", { files, tools });
  const published = await approve(call, initial, "new-app");
  assert.ok(published.version);
  const prompts = async () => (await workspace.listPrompts()).prompts.map(p => p.name);
  assert.ok((await prompts()).includes("teamlog.recent"));
  const invoke = (client, tool, input = {}) => client("runtap_call", { tool: app + "." + tool, input });
  assert.deepEqual(await invoke(call, "list"), { notes: [] });
  await assert.rejects(call("runtap_query", {tool:app+".record", input:{message:"must not run"}}), /can write/);
  assert.deepEqual(await call("runtap_query", {tool:app+".list"}), {notes:[]});
  assert.match((await call("runtap_search", {query:app+"."+app})).next, /No matching tool/);
  const write = await call("runtap_search", {query:app+".record"});
  assert.match(write.next, /runtap_call.*teamlog.record/);
  assert.deepEqual(write.granted, [{app, tool:"record"}]);
  await invoke(call, "record", { message: "preserve this" });
  const plan = {
    name:"Monday team check-in", run_as:"personal", cron:{expression:"0 9 * * MON", timezone:"UTC"},
    steps:[{tool:"record",input:{message:"weekly"}}],
  };
  const proposal = await request("workflow", { plan });
  const flow = await approve(call, proposal, "workflow");
  assert.ok(flow.id);
  assert.equal(flow.name, plan.name);
  const next = await connect();
  const active = () => next("runtap_read", { topic:"schedules" });
  const handoff = await active();
  const summary = handoff.schedules.find(rule => rule.name === plan.name);
  assert.equal(summary.app_id, app);
  assert.equal(summary.id, flow.id);
  assert.deepEqual(summary.cron, plan.cron);
  assert.deepEqual(summary.tools, ["teamlog.record"]);
  assert.match(handoff.next, /runtap_request/);
  assert.match(handoff.execution, /computer.*awake/i);
  assert.ok(!JSON.stringify(handoff).includes("weekly"));
  const ownSchedules = () => next("runtap_read", { topic:"schedules", app });
  const [discovered] = (await ownSchedules()).schedules;
  assert.equal(discovered.id, flow.id);
  assert.equal(discovered.name, plan.name);
  await page.getByRole("link", { name: "Automations", exact: true }).click();
  const pause = page.getByRole("button", { name: /^Pause Monday team check-in/ });
  await pause.click();
  const resume = page.getByRole("button", { name: /^Resume / });
  await resume.waitFor();
  await page.reload();
  await resume.click();
  await pause.waitFor();
  assert.equal((await ownSchedules()).schedules[0].paused, false);
  const limited = await next("runtap_request", {action:"workflow", app, plan});
  const scheduled = await approve(next, limited, "workflow-only");
  await page.getByRole("link", { name: "Automations", exact: true }).click();
  const similar = page.getByRole("button", { name: new RegExp("^Pause .*" + scheduled.id.slice(0,8) + "$") });
  await similar.click();
  await page.getByRole("button", { name: /^Resume / }).waitFor();
  const separate = (await ownSchedules()).schedules;
  assert.equal(separate.find(rule => rule.id === scheduled.id).paused, true);
  assert.equal(separate.find(rule => rule.id === flow.id).paused, false);
  await assert.rejects(invoke(next, "record", {message:"no interactive access"}));
  await approve(next, await next("runtap_request", {action:"control",app,schedule:scheduled.id,command:"cancel"}), "cancel");
  assert.deepEqual((await active()).schedules.filter(row => row.app_id === app).map(row => row.id), [flow.id]);
  const source = () => next("runtap_read", { topic:"source", app });
  await assert.rejects(source(), /Request access with edit=true from an app editor to maintain this app/);
  await assert.rejects(next("runtap_status", { request_id:proposal.request_id }), /Request unavailable/);
  const maintenance=await next("runtap_request", { action:"access",app,tools:["list"],edit:true });
  const permission=await approve(next, maintenance, "maintenance");
  assert.equal(permission.tool.name,"list");
  assert.equal(permission.version,published.version);
  const previous = await source();
  assert.deepEqual(previous.files, files);
  const { schedules } = await next("runtap_read", { topic:"schedules", app });
  assert.equal(schedules.find(schedule => schedule.id === flow.id).id, flow.id);
  await approve(next, await next("runtap_request", { action:"control",app,schedule:flow.id,command:"pause" }), "pause");
  assert.equal((await ownSchedules()).schedules.find(schedule => schedule.id === flow.id).paused, true);
  const edit = {action:"workflow",app,plan:{schedule:flow.id,name:"Tuesday team check-in",cron:{expression:"30 10 * * TUE",timezone:"UTC"}}};
  const editSchedule = () => next("runtap_request",edit);
  const rejected = await editSchedule();
  await page.goto(rejected.approval_url);
  await page.getByRole("button",{name:"Deny request"}).waitFor();
  const text = await page.locator("body").innerText();
  assert.match(text,/Change schedule/);
  assert.match(text,/Monday team check-in/);
  assert.ok(text.includes("Every Mon at 09:00 (UTC)") && text.includes("Every Tue at 10:30 (UTC)"));
  assert.match(text,/stays paused/);
  assert.ok(text.includes("weekly"));
  await page.getByRole("button",{name:"Deny request"}).click();
  await page.getByRole("status").filter({hasText:"Request denied"}).waitFor();
  assert.equal((await next("runtap_status",{request_id:rejected.request_id})).status,"denied");
  assert.equal((await active()).schedules.find(s=>s.id===flow.id).name,plan.name);
  const pendingEdit = await editSchedule();
  const changed = await approve(next,pendingEdit,"edit-schedule");
  assert.equal(changed.id,flow.id);
  assert.equal(changed.next_due,null);
  assert.equal((await next("runtap_status",{request_id:pendingEdit.request_id})).id,flow.id);
  const revised = (await active()).schedules.filter(s=>s.app_id===app);
  assert.equal(revised.length,1);
  assert.equal(revised[0].name,edit.plan.name);
  assert.deepEqual(revised[0].cron,edit.plan.cron);
  assert.equal(revised[0].id,flow.id);
  assert.equal(revised[0].paused,true);
  assert.match((await active()).next,/plan.schedule/);
  const restore = await request("workflow", {plan:{schedule:flow.id,name:plan.name,cron:plan.cron}});
  assert.equal((await approve(call, restore, "restore-schedule")).id,flow.id);
  assert.equal((await active()).schedules.find(s=>s.id===flow.id).name,plan.name);
  assert.equal((await next("runtap_status",{request_id:pendingEdit.request_id})).name,edit.plan.name);
  console.log("PASS Second client changed the timing of a paused schedule after denial, preserving its identity, steps and paused state.");
  const update = {action:"deploy",app,base:previous.base,tools:["list"],files:{ ...files, "app.ts":files["app.ts"].replace("List the latest","Show the latest") }};
  assert.notDeepEqual(update.files, files);
  await approve(next, await next("runtap_request", update), "update");
  assert.deepEqual((await invoke(next,"list")).notes.map(note=>note.message),["preserve this"]);
  await assert.rejects(invoke(call,"list"));
  await assert.rejects(call("__runtap.execute", {
    tools: ["teamlog.list"], code: "return true;",
  }), /version changed/i);
  const found = await call("__runtap.execute", {
    code: 'return (await tools.search("teamlog")).map(tool => tool.name);',
  });
  assert.deepEqual(found.result, []);
  const old=await next("runtap_status",{request_id:maintenance.request_id});
  const first=await call("runtap_status",{request_id:initial.request_id});
  for (const receipt of [old,first]){
    assert.equal(receipt.status,"approved");
    assert.equal(receipt.version,published.version);
    assert.equal(receipt.tool,undefined);
    assert.equal(receipt.use_runtap_query_for,undefined);
    assert.match(receipt.next,/past approval/);
  }
  assert.ok((await request("access",{edit:true})).already_granted);
  assert.deepEqual((await call("runtap_read",{topic:"source",app})).files,update.files);
  assert.ok(!(await prompts()).includes("teamlog.recent"));
  await assert.rejects(workspace.getPrompt({name:"teamlog.recent"}));
  const stale = await call("runtap_search", {query:app});
  assert.deepEqual(stale.installed, [app]);
  assert.deepEqual(stale.granted, []);
  assert.deepEqual(stale.needs_review, [app]);
  assert.match((await call("runtap_search", {query:app+".list"})).next, /runtap_request.*access/);
  const outdated = await call("runtap_search", {query:"TEAMLOG.LIST"});
  assert.deepEqual(outdated.needs_review, [app]);
  assert.deepEqual(outdated.granted, []);
  assert.match(outdated.next, /runtap_request.*access/);
  const updated = await next("runtap_search", {query:"TEAMLOG.LIST"});
  assert.deepEqual(updated.granted, [{app, tool:"list"}]);
  assert.match(updated.next, /runtap_query.*teamlog.list/);
  const current = await next("runtap_search", {query:app});
  assert.deepEqual(current.granted, [{app, tool:"list"}]);
  assert.deepEqual((await next("runtap_search", {query:app, after:app})).installed, []);
  await page.getByRole("link", { name: "Connections", exact: true }).click();
  await page.getByText(/Version changed for teamlog/).waitFor();
  await page.getByRole("link", { name: "Integrations", exact: true }).click();
  await page.getByText(/Version changed · Review tools again/).waitFor();
  await assert.rejects(next("runtap_request", update));
  await accountHints(page, call, next, approve);
  await pairedAccess(page, call, next, evidence, proposal.request_id);
  await page.close();
  console.log("PASS isolated app deployment, schedule, second connection review, pause, update, retained data and stale grant rejection.");
}

async function pairedAccess(page, owner, other, evidence, foreign) {
  const grouped = () => other("runtap_request",{action:"access",tools:["journal.list","weekly.stats"]});
  const review = await grouped();
  assert.equal(review.status,"pending");
  assert.deepEqual(await grouped(),review);
  const check = () => other("runtap_status",{request_id:review.request_id});
  await assert.rejects(owner("runtap_status",{request_id:review.request_id}),/Request unavailable/);
  await page.goto(review.approval_url);
  const decide = name => page.getByLabel("Agent request",{exact:true}).filter({hasText:name});
  await decide("weekly.stats").getByRole("button",{name:"Approve request"}).waitFor();
  await decide("journal.list").getByRole("button",{name:"Deny request"}).waitFor();
  if(evidence)await page.screenshot({path:join(evidence,"related-access.png"),fullPage:true,animations:"disabled"});
  await decide("journal.list").getByRole("button",{name:"Deny request"}).click();
  await page.getByText("Request denied",{exact:true}).waitFor();
  assert.equal((await check()).status,"pending");
  await page.reload();
  await decide("weekly.stats").getByRole("button",{name:"Approve request"}).click();
  await page.getByText("Request approved",{exact:true}).waitFor();
  const outcome = await check();
  assert.deepEqual(outcome.results.map(item=>[item.app,item.status]),[["journal","denied"],["weekly","approved"]]);
  const mixed = await other("runtap_status", {request_id: foreign + "." + review.request_id});
  assert.deepEqual(mixed.results.slice(1), outcome.results);
  const [{next, ...unavailable}] = mixed.results;
  assert.deepEqual(unavailable, {request_id:foreign, status:"unavailable"});
  assert.match(next, /original connection/);
  await assert.rejects(other("runtap_status", {request_id:review.request_id + "."}), /Provide one request_id/);
  assert.deepEqual(await other("runtap_query",{tool:"weekly.stats"}),{total:17});
  await assert.rejects(other("runtap_query",{tool:"journal.list"}),/outside the agent grant/);
  console.log("PASS One link for related requests kept separate decisions across refresh. Another connection had no access to the receipts.");
}

async function accountHints(page, owner, other, approve) {
  const app = "weekly";
  const origin = new URL(page.url()).origin;
  const provider = "https://runtap-account-fixture.invalid";
  const files = {"app.ts":`
    import { defineApp } from "@runtap/sdk";
    const read = {
      readOnly: true, input: {type:"object"},
      async run({sql}) { return (await sql.query("SELECT 17 AS total"))[0]; }
    };
    export default defineApp({
      name:"Weekly summary",
      accounts: {
        work: {scope:"personal", origin:"${provider}"},
        second: {scope:"personal", origin:"${provider}"},
        team: {scope:"app", origin:"${provider}"}
      },
      tools: {
        stats: read,
        privateStats: {...read, network:{accounts:["work"]}},
        sharedStats: {...read, network:{accounts:["team"]}},
        optionalStats: {...read, network:{accounts:["work","second"]}}
      }
    });
  `};
  const tools = ["stats","privateStats","sharedStats","optionalStats"];
  const setup = await owner("runtap_request",{action:"deploy",app,files,tools});
  const deployed = await approve(owner,setup,"mixed-authority",app);
  const inspect = (call,tool) => call("runtap_read",{topic:"app",app,tool});
  const before = await inspect(other, "privateStats");
  assert.equal(before.account, "may_use");
  assert.equal(before.setup_url, undefined);
  const absent = await inspect(owner, "privateStats");
  assert.equal(absent.account, "unavailable");
  assert.equal(absent.connection_url, undefined);
  assert.equal(new URL(absent.setup_url).origin,origin);
  await page.goto(absent.setup_url);
  assert.equal(await page.getByLabel("Account purpose", {exact:true}).inputValue(), "work");
  assert.equal(new URL(page.url()).searchParams.get("tool"), "privateStats");
  const shared = await inspect(owner, "sharedStats");
  assert.equal(shared.account, "shared");
  assert.equal(shared.setup_url,undefined);
  const request = async (path, data, method="POST") => {
    const response = await page.request.fetch(origin + "/api/" + path, {method,headers:{origin},data});
    assert.ok(response.ok(), path + " returned " + response.status());
    if (response.status() !== 204) return response.json();
  };
  const secretName = "Budget planning";
  const account = await request("accounts",{origin:provider,label:secretName,token:"fixture"});
  for(const name of ["work","team"]) {
    await request("apps/" + app + "/accounts/" + name, {account:account.id, version:deployed.version, expected_link:""}, "PUT");
  }
  assert.deepEqual(await inspect(other, "privateStats"), before);
  assert.deepEqual(await inspect(owner, "sharedStats"), shared);
  const linked = await inspect(owner, "privateStats");
  assert.equal(linked.account, "connected");
  for (const response of [before,absent,shared,linked]) {
    const data = JSON.stringify(response);
    assert.ok(!data.includes(account.id) && !data.includes(secretName));
  }
  for(const tool of ["stats","optionalStats"]) {
    const hint = await inspect(owner,tool);
    assert.equal(hint.account,"may_use");
    assert.equal(hint.setup_url,undefined);
    assert.deepEqual(await owner("runtap_query",{tool:app+"."+tool}),{total:17});
  }
  console.log("PASS mixed apps can read local data without all accounts. Unauthorized discovery and shared account responses are identical before and after linking.");
}
