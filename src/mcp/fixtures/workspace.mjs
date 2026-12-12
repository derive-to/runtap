import assert from "node:assert/strict";
import { join } from "node:path";

export async function maintainApp({ call, connect, context, evidence }) {
  const page = await context.newPage();
  const app = "teamlog";
  const request = (action, data) => call("runtap_request", { action, app, ...data });
  async function approve(client, proposal, name) {
    await page.goto(proposal.approval_url);
    const button = page.getByRole("button", { name: "Approve request" });
    await button.waitFor();
    assert.ok((await page.locator("body").innerText()).includes(app));
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
    if (evidence) await page.screenshot({path:join(evidence, name + ".png"), fullPage:true});
    await button.press("Enter");
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const receipt = await client("runtap_status", { request_id: proposal.request_id });
    assert.equal(receipt.status, "approved");
    return receipt;
  }

  const { files } = await call("runtap_read", { topic: "starter" });
  const tools = ["record","list"];
  const checked = await call("runtap_read", { topic:"check", files, tests:[
    {tool:"record",input:{message:"test only"}}, {tool:"list",input:{}},
  ] });
  assert.equal(checked.valid, true);
  assert.equal(checked.results[1].output.notes[0].message, "test only");
  await approve(call, await request("deploy", { files, tools }), "new-app");
  const invoke = (client, tool, input = {}) => client("runtap_call", { tool: app + "." + tool, input });
  assert.deepEqual(await invoke(call, "list"), { notes: [] });
  await invoke(call, "record", { message: "preserve this" });
  const plan = {
    run_as:"personal", cron:{expression:"0 9 * * MON", timezone:"UTC"},
    steps:[{tool:"record",input:{message:"weekly"}}],
  };
  const proposal = await request("workflow", { plan });
  const flow = await approve(call, proposal, "workflow");
  assert.ok(flow.id);
  const next = await connect();
  const source = () => next("runtap_read", { topic:"source", app });
  await assert.rejects(source(), /Request access with edit=true from an app editor to maintain this app/);
  await assert.rejects(next("runtap_status", { request_id:proposal.request_id }), /Request unavailable/);
  await approve(next, await next("runtap_request", { action:"access",app,tools:["list"],edit:true }), "maintenance");
  const previous = await source();
  assert.deepEqual(previous.files, files);
  const { schedules } = await next("runtap_read", { topic:"schedules", app });
  assert.equal(schedules[0].id, flow.id);
  await approve(next, await next("runtap_request", { action:"control",app,schedule:flow.id,command:"pause" }), "pause");
  assert.equal((await next("runtap_read", { topic:"schedules", app })).schedules[0].paused, true);
  const update = {action:"deploy",app,base:previous.base,tools:["list"],files:{ ...files, "app.ts":files["app.ts"].replace("List the latest","Show the latest") }};
  assert.notDeepEqual(update.files, files);
  await approve(next, await next("runtap_request", update), "update");
  assert.deepEqual((await invoke(next,"list")).notes.map(note=>note.message),["preserve this"]);
  await assert.rejects(invoke(call,"list"));
  await assert.rejects(next("runtap_request", update));
  await page.close();
  console.log("PASS isolated app deployment, schedule, second connection review, pause, update, retained data and stale grant rejection.");
}
