import assert from "node:assert/strict";
import { join } from "node:path";

export async function maintainApp({ call, connect, context, evidence, workspace }) {
  const page = await context.newPage();
  const app = "teamlog";
  const request = (action, data) => call("runtap_request", { action, app, ...data });
  async function approve(client, proposal, name) {
    await page.goto(proposal.approval_url);
    const button = page.getByRole("button", { name: "Approve request" });
    await button.waitFor();
    if (["workflow", "workflow-only", "pause", "cancel"].includes(name)) {
      await page.getByRole("heading", { name: /Monday team check-in/ }).waitFor();
    }
    assert.ok((await page.locator("body").innerText()).includes(app));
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
  const update = {action:"deploy",app,base:previous.base,tools:["list"],files:{ ...files, "app.ts":files["app.ts"].replace("List the latest","Show the latest") }};
  assert.notDeepEqual(update.files, files);
  await approve(next, await next("runtap_request", update), "update");
  assert.deepEqual((await invoke(next,"list")).notes.map(note=>note.message),["preserve this"]);
  await assert.rejects(invoke(call,"list"));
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
  await page.close();
  console.log("PASS isolated app deployment, schedule, second connection review, pause, update, retained data and stale grant rejection.");
}
