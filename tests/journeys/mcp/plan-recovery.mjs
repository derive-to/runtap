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
  await retired.getByRole("button", { name: "Pause schedule" }).click();
  await retired.getByText("Paused", { exact: true }).waitFor();
  assert.equal((await api(path + "/schedules"))[0].next_due, null);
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
  const reviewStart = async (proposal, due, screenshot) => {
    await page.goto(proposal.approval_url);
    const start = await page.evaluate(time => new Date(time).toLocaleString(), due);
    await page.getByText("Starts " + start, { exact: true }).waitFor();
    if (evidence) await page.getByRole("region", { name: "Agent request" }).screenshot({ path: evidence + "/" + screenshot });
  };
  await reviewStart(request, plan.due_at, "future-interval.png");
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
  console.log("PASS Failed run identified by input. A paused, retired plan kept the original start, interval and mappings. The replacement required fresh approval and ran zero times.");

  const hour = 3_600_000;
  plan.due_at = Date.now() - 3.5 * hour;
  plan.steps[1].from_previous.message = "/missing";
  const late = await call("runtap_request", {action: "workflow", app, plan});
  assert.equal(late.status, "pending");
  await reviewStart(late, plan.due_at, "overdue-interval.png");
  assert.equal(await page.getByText("If the start time has passed, one run is due on approval.").count(), 1);
  await page.getByRole("button", { name: "Approve request", exact:true }).click();
  await page.getByRole("status").filter({hasText:"Request approved"}).waitFor();
  const signal = AbortSignal.timeout(10000);
  let [suspended] = await api(path + "/schedules");
  while (!suspended.suspended) {
    await delay(50, undefined, { signal });
    [suspended] = await api(path + "/schedules");
  }
  assert.deepEqual((await api(path + "/workflows")).map(run => run.id), [suspended.last_workflow]);
  assert.equal(suspended.last_failure, "invalid_input");
  assert.equal(suspended.next_due, null);
  const saved = path + "/schedules/" + suspended.id;
  assert.deepEqual((await api(saved)).plan, { ...plan, due_at: plan.due_at + 4 * hour });
  const inspect = async () => (await call("runtap_read", { topic: "schedules", schedule: suspended.id })).schedules[0];
  const change = async tool => {
    const request = await call("runtap_request", { action: "workflow", app,
      plan: { schedule: suspended.id, steps: [{ tool, input: {} }] },
    });
    await page.goto(request.approval_url);
    await page.getByRole("button", { name: "Approve request", exact: true }).click();
    await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
    const receipt = await call("runtap_status", { request_id: request.request_id });
    assert.equal(receipt.id, suspended.id);
    await page.goto(receipt.runs_url);
    const row = page.locator("#schedule-" + suspended.id);
    await row.getByText(/Last run ·|Waiting for the first run/).first().waitFor();
    assert.equal(await row.getByText("Waiting for the first run").count(), 0);
    const planned = row.getByRole("list", { name: "Scheduled steps" });
    await planned.locator(`[title="${app}.${tool}"]`).waitFor();
    assert.doesNotMatch(await planned.innerText(), /Completed|Failed|View result|View details/i);
    return row.getByRole("link", { name: /^View (result|details)$/ }).evaluateAll(links =>
      links.map(link => [link.closest("li").querySelector("span[title]").title, link.getAttribute("href")]));
  };
  const results = run => run.steps.map(step => [step.app_id + "." + step.tool,
    "/apps?app=" + step.app_id + "&view=runs&run=" + step.id]);
  const failedRun = await api(path + "/workflows/" + suspended.last_workflow);
  const before = await inspect();
  assert.deepEqual(before.last_run.steps.map(step => step.state), ["completed", "failed"]);
  const repaired = await change("summarize");
  const after = await inspect();
  assert.equal(after.paused, false);
  assert.ok(after.next_due > Date.now());
  await api(saved + "/run", "POST");
  const deadline = AbortSignal.timeout(10000);
  let [completed] = await api(path + "/schedules");
  while (completed.last_state !== "completed") {
    await delay(50, undefined, { signal: deadline });
    [completed] = await api(path + "/schedules");
  }
  const completedRun = await api(path + "/workflows/" + completed.last_workflow);
  const edited = await change("rejected");
  assert.deepEqual({ repaired, edited, history: after.last_run }, {
    repaired: results(failedRun), edited: results(completedRun), history: before.last_run,
  });
  assert.equal(after.last_failure, "invalid_input");
  assert.equal(after.edited_since_last_run, true);
  assert.equal(completed.edited_since_last_run, undefined);
  assert.equal(after.issue, undefined);
  console.log("PASS Repairs preserved earlier results in Runs and MCP. Changing a completed schedule kept the old result on the tool that ran.");
  await api(saved, "DELETE");
  console.log("PASS Overdue replacement showed its catch-up before approval. The suspended plan kept its next interval after the missed runs.");

  const standalone = await api(path + "/schedules", "POST", {
    name: "First draft", run_as: "personal", due_at: Date.now() + 3600000,
    every_seconds: 3600, tool: "summarize", input: { title: "Original" },
  });
  const controlPath = path + "/schedules/" + standalone.id;
  await api(controlPath + "/run", "POST");
  const until = AbortSignal.timeout(10000);
  let result;
  do {
    await delay(50, undefined, { signal: until });
    result = (await api(path + "/schedules")).find(r => r.id === standalone.id);
  } while (result.last_state !== "completed");
  const edit = await call("runtap_request", { action: "workflow", app, plan: {
    schedule: standalone.id, steps: [{ tool: "rejected", input: {} }, { tool: "summarize", input: {} }],
  }});
  await page.goto(edit.approval_url);
  await page.getByRole("button", { name: "Approve request", exact: true }).click();
  await page.getByRole("status").filter({ hasText: "Request approved" }).waitFor();
  const status = await call("runtap_status", { request_id: edit.request_id });
  assert.equal(status.id, standalone.id);
  const detail = await call("runtap_read", { topic: "schedules", schedule: standalone.id });
  await page.goto(detail.runs_url);
  const current = page.locator("#schedule-" + standalone.id);
  await current.getByText("Scheduled steps", { exact: true }).waitFor();
  assert.deepEqual(detail.schedules[0].last_run?.steps.map(s => [s.tool, s.state]), [[app + ".summarize", "completed"]]);
  await current.getByRole("link", { name: "View last run" }).click();
  await page.locator("#run-" + result.last_job).getByText(/Original/).first().waitFor();
  await api(controlPath, "DELETE");
  console.log("PASS Editing a one-tool schedule kept its original run separate from the new workflow in MCP and Runs.");
}
