import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/rt-workflow-");
const source = await readFile(new URL("./authored-workflow.ts", import.meta.url), "base64");
const daemon = spawn(binary, ["--profile", profile, "serve"], { env: { ...process.env, HOME: profile, RUNTAP_VAULT_KEY_FILE: undefined }, stdio: ["ignore", "pipe", "inherit"] });
const exited = once(daemon, "exit");
let browser;

try {
  const lines = createInterface({ input: daemon.stdout })[Symbol.asyncIterator]();
  const { value: ready } = await lines.next();
  const { value: pair } = await lines.next();
  const origin = ready.split(" ")[1];
  assert.ok(pair.startsWith("Pair " + origin));

  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const context = await browser.newContext();
  const page = await context.newPage();
  page.setDefaultTimeout(12_000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  page.on("response", response => {
    if (response.status() >= 400 && new URL(response.url()).pathname.startsWith("/assets/")) {
      errors.push(`Asset HTTP ${response.status()} ${new URL(response.url()).pathname}`);
    }
  });
  await page.goto(pair.slice(5));
  const apps = page.getByRole("link", { name: "Apps", exact: true });
  await apps.waitFor().catch(async error => {
    throw new Error(`${error.message}\n${errors.join("\n")}\n${await page.locator("body").innerText()}`);
  });
  const request = async (method, path, data, status) => {
    const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin } });
    assert.equal(response.status(), status, await response.text());
    if (status !== 204) return response.json();
  };
  await request("POST", "/api/apps", { id: "workflow-ledger" }, 201);
  const saved = await request("PUT", "/api/apps/workflow-ledger/source", { files: [{ path: "app.ts", base64: source }] }, 200);
  await request("POST", "/api/apps/workflow-ledger/deploy", saved, 200);

  await page.reload();
  await apps.click();
  await page.getByRole("button", { name: "workflow-ledger", exact: true }).click();
  await page.getByRole("button", { name: "Runs", exact: true }).click();
  const panel = page.getByRole("region", { name: "App workflows" });
  await panel.getByLabel("Workflow", { exact: true }).selectOption("deliver");
  await panel.getByLabel("text", { exact: true }).fill("browser note");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  await panel.getByText("deliver · Complete", { exact: true }).waitFor();
  const result = panel.locator("pre").filter({ hasText: "BROWSER NOTE" });
  assert.deepEqual(JSON.parse(await result.textContent()), { text: "BROWSER NOTE" });

  await panel.getByLabel("Workflow", { exact: true }).selectOption("later");
  await panel.getByLabel("text", { exact: true }).fill("later");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  await panel.getByText("later · Waiting", { exact: true }).waitFor();
  await panel.getByRole("button", { name: "Terminate run", exact: true }).click();
  await panel.getByText("later · Terminated", { exact: true }).waitFor();

  async function startReview(panel, workflow, text) {
    await panel.getByLabel("Workflow", { exact: true }).selectOption(workflow);
    await panel.getByLabel("text", { exact: true }).fill(text);
    await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
    await panel.getByText(workflow + " · Review required", { exact: true }).waitFor();
    return panel.getByRole("link", { name: "Review step", exact: true });
  }
  const action = await startReview(panel, "reviewed", "Share a note");
  const url = new URL(await action.getAttribute("href"), origin).href;
  await page.getByRole("link", { name: /^Approvals/ }).first().click();
  const entry = page.getByRole("link", { name: /preview.*workflow-ledger\.inspect/ });
  assert.equal(new URL(await entry.getAttribute("href"), origin).href, url);
  const approve = panel.getByRole("button", { name: "Approve step", exact: true });
  const held = Promise.withResolvers();
  await page.route("**/jobs/*/approval", route => held.promise.then(() => route.continue()), { times: 1 });
  await entry.click();
  await panel.getByText("Step: preview", { exact: true }).waitFor();
  assert.ok(await approve.isHidden());
  held.resolve();
  const count = async () => (await request("POST", "/api/apps/workflow-ledger/tools/count", {}, 200)).total;
  for (const [step, text] of [["preview", "Share a note"], ["confirm", "Share a note"], ["save", "SHARE A NOTE"]]) {
    await panel.getByText("Step: " + step, { exact: true }).waitFor();
    await panel.getByText(text, { exact: true }).waitFor();
    assert.equal(page.url(), url);
    assert.equal(await count(), 1);
    await approve.click();
  }
  await panel.getByText("reviewed · Complete", { exact: true }).waitFor();
  await page.reload();
  await panel.getByText("reviewed · Complete", { exact: true }).waitFor();
  assert.ok(await approve.isHidden());
  assert.equal(await count(), 2);

  await panel.getByRole("link", { name: "All workflows" }).click();
  await (await startReview(panel, "gated", "Do not save")).click();
  await panel.getByText("Do not save", { exact: true }).waitFor();
  await panel.getByRole("button", { name: "Decline and stop" }).click();
  await panel.getByText("gated · Terminated", { exact: true }).waitFor();
  await page.reload();
  await panel.getByText("gated · Terminated", { exact: true }).waitFor();
  assert.ok(await approve.isHidden());
  assert.equal(await count(), 2);

  const invite = await request("POST", "/api/members", { label: "Mira" }, 201);
  const member = await browser.newPage({ viewport: { width: 390, height: 844 } });
  member.setDefaultTimeout(12_000);
  member.on("pageerror", error => errors.push(error.message));
  await member.goto(invite.link);
  for (const name of ["Accept invitation", "Continue to sign in", "Sign in"]) {
    await member.getByRole("button", { name, exact: true }).click();
  }
  await member.getByRole("link", { name: "Apps", exact: true }).first().waitFor();
  const membership = "/api/apps/workflow-ledger/members/" + invite.id;
  await request("PUT", membership, { role: "user" }, 204);
  await member.goto(origin + "/apps?app=workflow-ledger&view=runs");
  const mine = member.getByRole("region", { name: "App workflows" });
  await (await startReview(mine, "gated", "My personal decision")).click();
  await mine.getByText("My personal decision", { exact: true }).waitFor();
  const [job] = (await (await member.request.get(origin + "/api/mcp/pending")).json()).jobs;
  const path = origin + "/api/apps/workflow-ledger/jobs/" + job.id;
  const review = await (await member.request.get(path + "/approval")).json();
  assert.equal(review.input.text, "My personal decision");
  assert.deepEqual((await request("GET", "/api/mcp/pending", undefined, 200)).jobs, []);
  assert.equal((await page.request.get(path + "/approval")).status(), 404);
  const decide = owner => owner.request.post(path + "/approve", { headers: { Origin: origin }, data: { token: review.token } });
  assert.equal((await decide(page)).status(), 404);
  await request("PUT", membership, { role: null }, 204);
  assert.ok([403, 404].includes((await decide(member)).status()));
  await mine.getByRole("button", { name: "Approve step" }).waitFor({ state: "detached" });
  assert.equal(await count(), 2);

  await panel.getByRole("link", { name: "All workflows" }).click();
  await (await startReview(panel, "followup", "Pause for migration")).click();
  await panel.getByText("Pause for migration", { exact: true }).waitFor();
  const app = "/api/apps/workflow-ledger";
  const [pending] = (await request("GET", "/api/mcp/pending", undefined, 200)).jobs;
  const decision = app + "/jobs/" + pending.id;
  const proposal = await request("GET", decision + "/approval", undefined, 200);
  async function reviewDeployment(code) {
    const files = await request("GET", app + "/source", undefined, 200);
    files.files[0].base64 = Buffer.from(code).toString("base64");
    const staged = await request("PUT", app + "/source", files, 200);
    const { review } = await request("POST", app + "/deploy", staged, 202);
    return review;
  }
  const migrated = Buffer.from(source, "base64").toString().replace('NOT NULL)"]', 'NOT NULL)", "CREATE INDEX by_text ON records(text)"]');
  const activation = await reviewDeployment(migrated);
  const editor = await page.context().newPage();
  await editor.setViewportSize({ width: 390, height: 844 });
  await editor.goto(origin + "/apps?app=workflow-ledger&view=deployments");
  await editor.getByRole("button", { name: "Deploy revision" }).click();
  const deployment = editor.locator("#activation-review");
  await deployment.waitFor();
  const evidence = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
  if (evidence) await deployment.screenshot({path:join(evidence, "migration-review.png")});
  const changes = deployment.locator("details").filter({hasText: "Database changes (1)"});
  assert.equal(await changes.count(), 1);
  await changes.getByText("Database changes (1)", { exact:true }).press("Enter");
  await changes.getByText("CREATE INDEX by_text ON records(text)", {exact:true}).waitFor();
  assert.equal(await changes.locator("pre").count(), 1);
  assert.deepEqual(activation.migrations, ["CREATE INDEX by_text ON records(text)"]);
  assert.ok(await editor.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth));
  if (evidence) await deployment.screenshot({path:join(evidence, "migration-open.png")});
  await deployment.getByRole("button", {name: "Confirm activation"}).click();
  await editor.getByText("Build activated.", { exact: true }).waitFor();
  await editor.close();
  console.log("PASS activation shows only the unapplied SQL before the editor confirms.");
  const paused = "Restore the original app version to review this step. If a database migration prevents that, terminate the run and check completed steps before starting again.";
  const stale = await request("POST", decision + "/approve", { token: proposal.token }, 409);
  assert.equal(stale.error, paused);
  const staleClick = page.waitForResponse(response => response.url() === origin + decision + "/approve");
  await approve.click();
  assert.equal((await staleClick).status(), 409);
  await panel.getByText(paused, { exact: true }).waitFor();
  assert.ok(await approve.isHidden());
  assert.ok(await panel.getByRole("button", { name: "Decline and stop" }).isVisible());
  await page.reload();
  await panel.getByText("followup · Review paused", { exact: true }).waitFor();
  await panel.getByText(paused, { exact: true }).waitFor();
  assert.ok(await approve.isHidden());
  await panel.getByRole("button", { name: "Terminate run", exact: true }).click();
  await panel.getByText("followup · Terminated", { exact: true }).waitFor();
  await request("POST", decision + "/approve", { token: proposal.token }, 404);
  assert.deepEqual((await request("GET", "/api/mcp/pending", undefined, 200)).jobs, []);
  assert.equal(await count(), 2);
  console.log("PASS Inactive workflow review paused after a migration, rejected a stale approval and terminated without writing");

  await page.getByRole("link", { name: "All workflows" }).click();
  const jobs = new DatabaseSync(join(profile, "jobs.sqlite"), { timeout: 3000 });
  jobs.exec(`CREATE TRIGGER withhold_checkpoint BEFORE INSERT ON authored_workflow_checkpoints
    BEGIN SELECT RAISE(ABORT, 'waiting for storage'); END`);
  await panel.getByLabel("Workflow", { exact: true }).selectOption("quick");
  await panel.getByLabel("text", { exact: true }).fill("Save once");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  const deadline = AbortSignal.timeout(12000);
  while (await count() === 2) await delay(50, undefined, { signal: deadline });
  await panel.getByRole("button", { name: "Terminate run", exact: true }).click();
  await panel.getByText("quick · Terminating", { exact: true }).waitFor();
  await panel.getByText("Waiting for the current step to finish. Its changes may still be saved.").waitFor();
  assert.equal(await panel.getByRole("button", { name: "Terminate run", exact: true }).count(), 0);
  jobs.exec("DROP TRIGGER withhold_checkpoint");
  jobs.close();
  await panel.getByText("quick · Terminated", { exact: true }).waitFor();
  assert.equal(await count(), 3);

  await panel.getByLabel("Workflow", { exact: true }).selectOption("delayed");
  await panel.getByLabel("text", { exact: true }).fill("Stop before saving");
  await panel.getByRole("button", { name: "Start workflow", exact: true }).click();
  const sleeping = panel.getByText("delayed · Waiting", { exact: true });
  await sleeping.waitFor();
  const withoutWorkflows = migrated.replace(/  workflows: \{.*?\n  tools: \{/s, "  tools: {");
  const removal = await reviewDeployment(withoutWorkflows);
  assert.deepEqual(removal.migrations, []);
  await request("POST", app + "/activation-review", { token: removal.token }, 200);
  await page.reload();
  await sleeping.click();
  assert.ok(await panel.getByLabel("Workflow", { exact: true }).isHidden());
  assert.ok(await panel.getByRole("button", { name: "Start workflow", exact: true }).isHidden());
  await panel.getByRole("button", { name: "Terminate run", exact: true }).click();
  await panel.getByText("delayed · Terminated", { exact: true }).waitFor();
  await page.reload();
  await panel.getByText("delayed · Terminated", { exact: true }).waitFor();
  await panel.getByText("deliver · Complete", { exact: true }).click();
  await panel.getByText("BROWSER NOTE", { exact: true }).waitFor();
  assert.equal(await count(), 3);
  console.log("PASS Removing every workflow kept past results and allowed a sleeping run to be stopped before it wrote");
  assert.deepEqual(errors, []);
  console.log("PASS Chromium started, reviewed, resumed and terminated workflows, including three distinct decisions on one URL, one reviewed write, no denied write and loss of member access");
} finally {
  await browser?.close();
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
