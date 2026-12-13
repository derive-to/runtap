import assert from "node:assert/strict";
import { setTimeout as delay } from "node:timers/promises";
import { dashboardSession } from "./dashboard.mjs";

export async function planRecovery({ page, origin, call }) {
  const { api } = dashboardSession(page, origin);
  const app = "reports";
  const path = "apps/" + app;
  const evidence = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
  const source = `import {defineApp} from "@runtap/sdk";
    export default defineApp({tools:{
      summarize:{readOnly:true, input:{type:"object"}, run:(_,input)=>input},
      rejected:{readOnly:true, input:{type:"object"}, run:()=>{throw new Error("Cannot deliver")}}
    }});`;
  await api("apps", "POST", { id: app });
  const put = (files) => api(path + "/source", "PUT", { files });
  await api(path + "/deploy", "POST", await put([{ path: "app.ts", base64: Buffer.from(source).toString("base64") }]));
  const view = origin + "/apps?app=" + app + "&view=runs&";
  const callFailure = async (recipient) => {
    const { id } = await api(path + "/jobs", "POST", {
      tool: "rejected", input: { recipient }, due_at: Date.now(), run_as: "personal",
    });
    const signal = AbortSignal.timeout(10000);
    while ((await api(path + "/jobs/" + id)).job.state !== "failed") await delay(50, undefined, { signal });
    return id;
  };
  const failed = await callFailure("Support");
  await callFailure("Finance");
  await page.goto(view + "run=" + failed);
  const row = page.locator("#run-" + failed);
  await row.getByText(/tool failed/i).waitFor();
  if (evidence) await row.screenshot({path: evidence + "/failed-run.png"});
  assert.ok((await row.innerText()).includes("Support"));
  assert.ok(!(await row.innerText()).includes("Finance"));

  const spec = { run_as: "personal", name: "Team digest", every_seconds: 3600, due_at: Date.now() + 3600000, steps: [
    { app_id: app, tool: "summarize", input: { title: "Product updates", recipient: "Support" }, from_previous: {}, approval_required: false },
    { app_id: "weekly", tool: "record", input: {}, from_previous: { message: "/title" }, approval_required: true },
  ]};
  const old = await api(path + "/workflows", "POST", spec);
  const control = path + "/schedules/" + old.id;
  const files = await api(path + "/source");
  files.files[0].base64 = Buffer.from(source.replace("=>input", "=>({...input, count:1})")).toString("base64");
  const next = await api(path + "/source", "PUT", files);
  const { review } = await api(path + "/deploy", "POST", next, 202);
  await api(path + "/activation-review", "POST", { token: review.token });
  await api(control + "/run", "POST", undefined, 409);
  await page.goto(view + "schedule=" + old.id);
  const retired = page.locator("#schedule-" + old.id);
  await retired.getByText(/Restore reports to/).waitFor();
  if (evidence) await retired.screenshot({path: evidence + "/retired-schedule.png"});
  const archived = await api(control);
  assert.deepEqual(archived.plan, spec);
  assert.deepEqual(Object.keys(archived).sort(), ["plan", "plan_json"]);
  await retired.getByText("View plan", {exact:true}).click();
  await retired.getByText("Product updates", {exact:true}).waitFor();
  await retired.getByText("/title", {exact:true}).waitFor();
  assert.equal(await retired.getByRole("button", {name: "Run now"}).count(), 0);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"], { origin });
  await retired.getByRole("button", { name: "Copy saved plan" }).click();
  const plan = JSON.parse(await page.evaluate(() => navigator.clipboard.readText()));
  assert.deepEqual(plan, spec);
  if (evidence) await retired.screenshot({path: evidence + "/saved-digest.png"});
  plan.steps[0].input.recipient = "Finance";
  const request = await call("runtap_request", {action: "workflow", app, plan});
  assert.equal(request.status, "pending");
  assert.deepEqual((await api(path + "/schedules")).map(item => item.id), [old.id]);
  await page.goto(request.approval_url);
  await page.getByText("Product updates", {exact:true}).waitFor();
  await page.getByText("Finance", { exact:true }).waitFor();
  assert.equal(await page.getByText("Support", {exact:true}).count(), 0);
  await page.getByRole("button", { name: "Approve request", exact:true }).click();
  await page.getByRole("status").filter({hasText:"Request approved"}).waitFor();
  const replacement = await call("runtap_status", {request_id:request.request_id});
  assert.equal(replacement.status, "approved");
  assert.notEqual(replacement.id, old.id);
  await api(control, "DELETE");
  const [active] = await api(path + "/schedules");
  assert.equal(active.id, replacement.id);
  assert.equal(active.last_job, null);
  assert.deepEqual((await api(path + "/schedules/" + active.id)).plan, plan);
  await api(path + "/schedules/" + active.id, "DELETE");
  console.log("PASS failed run identified by its own input. Retired plan recovered into a new MCP proposal, with a corrected recipient, exact inputs and mappings, fresh consent and zero execution.");
}
