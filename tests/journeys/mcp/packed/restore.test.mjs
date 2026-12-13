import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, renameSync } from "node:fs";
import { createServer } from "node:net";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { workspace } from "./workspace.mjs";

workspace("Local restore", async ({ home, cli, page, url, api, capture }) => {
  const profile = join(home, ".runtap");
  const backup = join(home, "stopped backup");
  const input = { message: "Release on Monday" };
  assert.equal(JSON.parse(cli("whoami")).mode, "local");
  cli("app", "install", "ledger", "notes");
  await page.goto(url.href);
  await page.getByRole("link", { name: "Connections", exact: true }).waitFor();
  const grant = await api("mcp/stdio-grants", { workspace: true, tools: [] });
  const stdio = () => spawnSync(join(home, ".local/bin/runtap"), ["stdio"], {
    cwd: home, env: { HOME: home, PATH: "/usr/bin:/bin", RUNTAP_MCP_STDIO_TOKEN: grant.token },
    input: "", timeout: 5000,
  });
  const series = await api("apps/notes/schedules", {
    tool: "record", run_as: "personal", due_at: Date.now() + 3600000, every_seconds: 3600, input,
  });
  const rule = "apps/notes/schedules/" + series.id;
  const job = await api("apps/notes/jobs", { tool: "record", run_as: "personal", due_at: Date.now() + 7000, input });
  assert.equal(job.state, "pending");
  const path = "apps/notes/jobs/" + job.id;
  const state = async () => (await api(path, undefined, "GET")).job.state;
  const open = async (...args) => {
    const boot = cli(...args);
    const link = new URL(boot.match(/^Pair (\S+)/m)[1]);
    assert.equal(link.origin, url.origin);
    await page.context().clearCookies();
    await page.goto(link.href);
    await page.getByRole("link", { name: "Connections", exact: true }).waitFor();
  };
  const expected = { notes: [{ id: 1, message: input.message }] };
  const list = () => JSON.parse(cli("app", "call", "notes", "list"));
  const awaitEffect = async () => {
    for (let i=0; i<100 && (await state()) !== "completed"; i++) await delay(200);
    assert.equal(await state(), "completed");
    assert.deepEqual(list(), expected);
  };
  cli("stop");
  cpSync(profile, backup, { recursive: true, preserveTimestamps: true });
  await open("start");
  await awaitEffect();
  console.log("source executed one scheduled action after the backup");
  cli("stop");
  renameSync(profile, join(home, "source"));
  renameSync(backup, profile);
  const occupied = createServer();
  await new Promise((resolve, reject) => occupied.once("error", reject).listen(0, "127.0.0.1", resolve));
  try {
    assert.throws(() => cli("start", "--review-restored", "--port", String(occupied.address().port)), /Port .* is busy/);
  } finally {
    occupied.close();
  }
  for (const args of [["start"], ["restart"]]) {
    await open(...args);
    assert.match(cli("status"), /resume-restored/);
    assert.equal((await page.request.get(url.origin + "/health")).status(), 204);
    assert.equal((await page.request.get(url.origin + "/ready")).status(), 503);
    assert.equal((await api("session", undefined, "GET")).restoring, true);
    assert.equal(await state(), "pending");
    assert.throws(list, /hold/);
    const blocked = stdio();
    assert.equal(blocked.status, 1);
    assert.match(blocked.stderr.toString(), /on hold/);
    for (const endpoint of ["/mcp", "/api/apps/notes/tools/record"]) {
      const result = await page.request.post(url.origin + endpoint, { headers: { Origin: url.origin }, data: input });
      assert.equal(result.status(), 503);
    }
    await api(rule, { paused: true }, "PATCH");
    const resume = await page.request.patch(url.origin + "/api/" + rule, {
      headers: { Origin: url.origin }, data: { paused: false },
    });
    assert.equal(resume.status(), 503);
  }
  cli("stop");
  await open("start", "--review-restored");
  await page.goto(url.origin + "/apps?app=notes&view=runs&run=" + job.id);
  await page.getByText("Restored backup.", { exact: true }).waitFor();
  const row = page.locator("#run-" + job.id);
  const cancel = row.getByRole("button", { name: "Cancel run" });
  await cancel.waitFor();
  assert.equal(await page.getByRole("button", { name: /Enable schedule|Run now/ }).count(), 0);
  assert.equal(await page.getByRole("button", { name: "Schedule a tool" }).count(), 0);
  await row.getByText(input.message, { exact: true }).waitFor();
  await capture("Review after restore");
  await cancel.click();
  await row.getByText(/^cancelled$/i).waitFor();
  await open("resume-restored");
  assert.equal((await page.request.get(url.origin + "/ready")).status(), 204);
  assert.equal(await state(), "cancelled");
  assert.equal((await api("apps/notes/schedules", undefined, "GET"))[0].manually_paused, true);
  assert.deepEqual(list(), { notes: [] });
  assert.throws(() => cli("resume-restored"), /No restored work/);
  assert.throws(() => cli("start", "--review-restored"), /Stop/);
  assert.deepEqual(JSON.parse(cli("app", "call", "notes", "record", "--input", JSON.stringify({ message: "After review" }))), {
    id: 1, saved: "After review",
  });
  assert.equal(stdio().status, 0);
  console.log("PASS stopped backup stays on hold across restarts. Reviewed cancellation prevents duplicate work. Tools and stdio resume.");
});

workspace("Recover an app during restore", context => recoverOwner(context, false));
workspace("Revoke a restored owner", context => recoverOwner(context, true));

async function recoverOwner({ cli, page, url, api, browser }, restoredMember) {
  const { origin } = url;
  await page.goto(url.href);
  await page.locator("#install-ledger").waitFor();
  const invite = await api("members", { label: "Former owner" });
  const member = await browser.newPage();
  const headers = { Origin: origin };
  const post = async (path, data) => {
    const reply = await member.request.post(origin + "/api/" + path, { headers, data });
    assert(reply.ok(), path + " returned " + reply.status());
    if (reply.status() !== 204) return reply.json();
  };
  const key = new URLSearchParams(new URL(invite.link).hash.slice(1)).get("invite");
  const account = await post("enroll", { subject: invite.id, key });
  await post("sign-in", { subject: invite.id, key: account.key });
  await post("catalog/install", { entry: "ledger", id: "handover" });
  const job = await post("apps/handover/jobs", {
    tool: "record", run_as: "app", due_at: Date.now() + 7000, input: { message: "Possible duplicate" },
  });
  assert.equal(job.state, "pending");
  if (!restoredMember) await api("members/" + invite.id, undefined, "DELETE");
  const path = "apps/handover/jobs/" + job.id;
  const transfer = "/api/members/" + invite.id + "/apps/handover";
  cli("stop");
  const boot = cli("start", "--review-restored");
  await page.context().clearCookies();
  await page.goto(boot.match(/^Pair (\S+)/m)[1]);
  await page.getByText("Restored backup.", { exact: true }).waitFor();
  assert.equal((await page.request.get(origin + "/api/" + path)).status(), 404);
  const invalid = await page.request.put(origin + transfer, { headers, data: { owner: invite.id } });
  assert.equal(invalid.status(), 403);
  await page.goto(origin + "/connection?view=members");
  await page.getByText("runtap resume-restored", { exact: true }).waitFor();
  if (restoredMember) {
    await post("sign-in", { subject: invite.id, key: account.key });
    await member.goto(origin + "/automations");
    await member.getByText("Restored backup.", { exact: true }).waitFor();
    assert.equal(await member.getByText("runtap resume-restored", { exact: true }).count(), 0);
    await member.getByText(/Each member must check/).waitFor();
    const revoke = page.getByRole("button", { name: "Revoke Former owner" });
    await revoke.waitFor();
    assert.equal(await page.getByRole("button", { name: /^Assign .* to / }).count(), 0);
    page.once("dialog", dialog => dialog.accept());
    await revoke.click();
  }
  const assign = page.getByRole("button", { name: /^Assign .* to / });
  await assign.waitFor();
  const response = page.waitForResponse(r => r.url() === origin + transfer && r.request().method() === "PUT");
  page.once("dialog", dialog => dialog.accept());
  await assign.click();
  assert.equal((await response).status(), 204);
  assert.ok(Number.isSafeInteger(job.due_at));
  await delay(Math.max(0, job.due_at - Date.now() + 200));
  assert.equal((await api(path, undefined, "GET")).job.state, "pending");
  assert.equal((await page.request.post(origin + "/api/apps/handover/tools/record", {
    headers, data: { message: "Still on hold" },
  })).status(), 503);
  await page.goto(origin + "/apps?app=handover&view=runs&run=" + job.id);
  const row = page.locator("#run-" + job.id);
  await row.getByText("Possible duplicate", { exact: true }).waitFor();
  await row.getByRole("button", { name: "Cancel run" }).click();
  await row.getByText(/^cancelled$/i).waitFor();
  cli("resume-restored");
  assert.deepEqual(JSON.parse(cli("app", "call", "handover", "list")), { notes: [] });
  console.log("PASS operator recovered an app with no editor during restore, reviewed and cancelled overdue work before resuming.");
}
