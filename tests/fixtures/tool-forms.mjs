import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/runtap-form-");
const source = `
import { defineApp } from "@runtap/sdk";

export default defineApp({
  name: "Forms fixture",
  tools: {
    record: {
      description: "Save a release record.",
      input: {
        type: "object",
        additionalProperties: false,
        required: ["reference", "policy", "channels"],
        properties: {
          reference: { title: "Reference", description: "Use a release ID such as RT-42.",
            type: "string", minLength: 1, pattern: "^RT-[0-9]+$" },
          priority: { title: "Priority", enum: [0, 1, 2], default: 1 },
          policy: {
            title: "Policy", type: "object", additionalProperties: false, required: ["notify", "weight"],
            properties: {
              notify: { title: "Notify", type: "boolean", default: false },
              weight: { title: "Weight", type: "number", default: 1.5 },
              note: { title: "Note", type: "string" },
            },
          },
          channels: {
            title: "Channels", type: "array", minItems: 1,
            items: {
              type: "object", required: ["name", "users"], additionalProperties: false,
              properties: {
                name: { title: "Channel", type: "string", minLength: 1 },
                users: { title: "Users", type: "integer" },
              },
            },
          },
          metadata: {
            title: "Metadata", type: "object",
            properties: { tag: { title: "Tag", type: "string" } },
          },
        },
      },
      run(_ctx, input) { return { input }; },
    },
    verify_ids: {
      input: { type: "object", required: ["user_id", "user-id"],
        properties: { user_id: { type: "string" }, "user-id": { type: "string" } } },
      run(_ctx, input) { return [input]; },
    },
    variant: {
      input: { anyOf: [{ const: false }, { type: "object" }] },
      run(_ctx, input) { return { input }; },
    },
  },
});
`;
const daemon = spawn(binary, ["--profile", join(profile, "profile"), "serve"], { env: { ...process.env, HOME: profile, RUNTAP_VAULT_KEY_FILE: undefined },
  stdio: ["ignore", "pipe", "inherit"],
});
const exited = once(daemon, "exit");
const output = createInterface({ input: daemon.stdout });
let browser;

try {
  const lines = output[Symbol.asyncIterator]();
  const address = (await lines.next()).value;
  const pairing = (await lines.next()).value;
  assert.match(address, /^Ready http:\/\/127\.0\.0\.1:/);
  assert.match(pairing, /^Pair http:\/\/127\.0\.0\.1:/);
  browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  page.setDefaultTimeout(10_000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  const exact = { exact: true };
  const button = name => page.getByRole("button", { name, ...exact });
  const toolForm = page.locator("#run-tool");
  const result = () => toolForm.locator("#tool-result");
  const field = name => page.getByLabel(name, exact);
  const run = button("Run tool");
  const waitResult = async expected => {
    await page.waitForFunction(() => document.querySelector("#tool-result").textContent);
    assert.deepEqual(JSON.parse(await result().textContent()), expected);
  };
  await page.goto(pairing.slice(5));
  await page.getByRole("link", { name: "Apps", ...exact }).click();
  await page.getByText("New app", exact).click();
  const { origin } = new URL(page.url());
  await page.context().grantPermissions(["clipboard-write", "clipboard-read"], { origin });
  await button("Copy prompt: Build with your agent").press("Enter");
  const prompt = page.getByRole("region", { name: "Build with your agent" });
  await prompt.getByRole("status").filter({ hasText: "Copied" }).waitFor();
  await prompt.getByText(await page.evaluate(() => navigator.clipboard.readText()), exact).waitFor();
  assert.deepEqual(await (await page.request.get(origin + "/api/apps")).json(), []);
  const git = page.getByRole("form", { name: "Deploy from Git", ...exact });
  await git.getByRole("textbox", { name: "App ID", ...exact }).fill("form-tools");
  await git.getByRole("button", { name: "Reserve app ID", ...exact }).click();
  await page.waitForURL(url => url.searchParams.get("app") === "form-tools" && url.searchParams.get("view") === "deployments");
  await page.getByRole("heading", { name: "Undeployed", ...exact }).waitFor();
  console.log("PASS copying the agent prompt leaves Apps empty and reserving a Git app ID opens Deployments");
  const file = join(profile,"app.ts");
  await writeFile(file, source);
  const cli = (...args) => JSON.parse(execFileSync(binary, ["--profile",join(profile,"profile"),"app",...args], {encoding:"utf8"}));
  cli("stage", "form-tools", file);
  const revision = cli("export","form-tools");
  assert.equal(Buffer.from(revision.files[0].base64, "base64").toString(),source);
  await button("Deploy revision").click();
  await page.getByRole("heading", { name: "Forms fixture", ...exact }).waitFor();
  await button("Tools").click();
  await toolForm.getByLabel("Tool", exact).selectOption("record");

  const reference = field("Reference");
  await page.getByText("Use a release ID such as RT-42.", exact).waitFor();
  assert.equal(await field("Priority").evaluate(select => select.selectedOptions[0].textContent), "1");
  assert.equal(await field("Notify").evaluate(select => select.selectedOptions[0].textContent), "false");
  assert.equal(await field("Weight").inputValue(), "1.5");
  assert.equal(await field("Tag").isVisible(), false);
  await run.click();
  assert.equal(await reference.evaluate(element => element.validity.valueMissing), true);

  await reference.fill("wrong-format");
  await run.click();
  await page.getByText("Channels needs at least 1 item.", exact).waitFor();
  await button("Add item to Channels").click();
  await field("Channel").fill("test");
  await field("Users").fill("2");
  await button("Add item to Channels").click();
  await field("Channel").nth(1).fill("discard");
  await field("Users").nth(1).fill("9");
  await button("Remove item 2 from Channels").click();
  assert.equal(await field("Users").count(), 1);
  await run.click();
  await page.getByText("The input does not match the tool schema.", exact).waitFor();

  await reference.fill("RT-42");
  await field("Users").fill("2.5");
  await run.click();
  await page.getByText(/^Users needs a whole number/).waitFor();
  await field("Users").fill("2");
  await field("Priority").selectOption({ label: "0" });
  await field("Include Metadata").check();
  await field("Tag").fill("from-browser");
  await run.click();
  const typed = {
    reference: "RT-42", priority: 0, policy: { notify: false, weight: 1.5 },
    channels: [{ name: "test", users: 2 }],
    metadata: { tag: "from-browser" },
  };
  await waitResult({ input: typed });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  await page.getByText("Schedule this tool", exact).click();
  await field("Run time").fill("2099-12-01T10:00");
  const scheduledResponse = page.waitForResponse(response => response.request().method() === "POST" && response.url().endsWith("/jobs"));
  await button("Schedule tool").click();
  const scheduled = await scheduledResponse;
  assert.deepEqual(scheduled.request().postDataJSON().input, typed);
  await page.getByText("Tool scheduled.", exact).waitFor();
  const { id } = await scheduled.json();
  assert.equal(new URL(page.url()).searchParams.get("run"), id);
  assert.equal(await button("Runs").getAttribute("aria-pressed"), "true");
  const pending = page.locator("#run-" + id);
  await pending.getByText("Record", exact).waitFor();
  await pending.getByText("pending", exact).waitFor();
  await pending.getByRole("button", { name: "Cancel run", ...exact }).press("Enter");
  await pending.getByText("cancelled", exact).waitFor();
  await button("Tools").click();

  await button("Add item to Channels").click();
  await toolForm.getByLabel("Tool", exact).selectOption("verify_ids");
  await toolForm.getByLabel("Tool", exact).selectOption("record");
  assert.equal(await field("Channel").count(), 2);
  assert.equal(await field("Channel").first().inputValue(), "test");
  await button("Remove item 2 from Channels").click();

  await field("Use JSON input").check();
  const raw = toolForm.getByLabel("Input JSON", exact);
  assert.deepEqual(JSON.parse(await raw.inputValue()), typed);
  await field("Use JSON input").uncheck();
  await reference.fill("RT-43");
  await field("Use JSON input").check();
  assert.equal(JSON.parse(await raw.inputValue()).reference, "RT-43");
  await raw.fill("  ");
  await run.click();
  await page.getByText("Input JSON is required.", exact).waitFor();
  await raw.fill("{");
  await run.click();
  await page.getByText("Input JSON needs valid JSON with finite numbers.", exact).waitFor();
  await toolForm.getByLabel("Tool", exact).selectOption("verify_ids");
  await field("user_id").fill("draft-test");
  await field("user-id").fill("other");
  await run.click();
  await waitResult([{ user_id: "draft-test", "user-id": "other" }]);
  await toolForm.getByLabel("Tool", exact).selectOption("record");
  assert.equal(await raw.inputValue(), "{");
  assert.equal(await reference.inputValue(), "RT-43");
  assert.equal(await field("Channel").inputValue(), "test");
  await raw.fill(JSON.stringify({ ...typed, metadata: { extra: true } }));
  await run.click();
  await waitResult({ input: { ...typed, metadata: { extra: true } } });

  await toolForm.getByLabel("Tool", exact).selectOption("variant");
  assert.equal(await field("Reference").count(), 0);
  assert.equal(await result().textContent(), "");
  assert.equal(await raw.inputValue(), "{}");
  await raw.fill("false");
  await run.click();
  await waitResult({ input: false });

  await toolForm.getByLabel("Tool", exact).selectOption("verify_ids");
  await field("user_id").fill("first");
  await field("user-id").fill("second");
  await run.click();
  await waitResult([{ user_id: "first", "user-id": "second" }]);
  for (const name of ["user_id", "user-id"]) {
    await page.getByRole("columnheader", { name, exact: true }).waitFor();
  }

  const plan = join(profile, "weekly.json");
  const [{digest}] = cli("versions", "form-tools");
  assert.match(digest, /^[0-9a-f]{64}$/);
  await writeFile(plan, JSON.stringify({
    run_as: "personal", due_at: Date.now() + 3600000, every_seconds: 3600,
    steps: [
      { tool: "record", input: { ...typed, reference: "RT-42" } },
      { tool: "record", version: "0".repeat(64), input: { ...typed, reference: "RT-43" } },
    ],
  }));
  assert.throws(() => cli("workflow", "form-tools", "--plan", plan), /A workflow step targets a different build/);
  assert.deepEqual(cli("schedules", "form-tools"), []);
  for (const reference of ["RT-42", "RT-43"]) {
    await writeFile(plan, JSON.stringify({
      name: "Release check " + reference,
      run_as: "personal",
      cron: { expression: "0 9 * * MON", timezone: "UTC" },
      steps: [{ tool: "record", version: reference === "RT-42" ? digest : undefined, input: { ...typed, reference } }],
    }));
    cli("workflow", "form-tools", "--plan", plan);
  }
  const [first, second] = cli("schedules", "form-tools");
  assert.equal(first.steps[0].version, digest);
  assert.equal(second.steps[0].version, digest);
  console.log("PASS a mismatched step version saved no schedule. Pinned and unpinned plans both resolved to the expected build.");
  await button("Runs").click();
  const schedule = id => page.locator("#recurring-schedules > li").filter({ hasText: id });
  await schedule(first.id).waitFor();
  await schedule(second.id).getByRole("button", { name: "Cancel schedule" }).click();
  await schedule(second.id).getByRole("button", { name: "Confirm cancellation" }).click();
  await schedule(second.id).waitFor({ state: "detached" });
  const history = cli("schedules", "form-tools");
  assert.deepEqual(history.filter(row => row.cancelled_at === null).map(row => row.id), [first.id]);
  assert.deepEqual(history.filter(row => row.cancelled_at > 0).map(row => row.id), [second.id]);

  assert.deepEqual([first.name, second.name].sort(), ["Release check RT-42", "Release check RT-43"]);
  await page.getByRole("link", { name: "Automations", exact: true }).click();
  const search = page.getByRole("searchbox", { name: "Find a schedule" });
  await search.fill(first.name);
  await page.getByRole("link", { name: new RegExp(first.name) }).click();
  await schedule(first.id).getByText(first.name, exact).waitFor();
  await page.goBack();
  assert.equal(await search.inputValue(), first.name);
  await page.getByRole("link", { name: new RegExp(first.name) }).click();
  const current = page.waitForResponse(r => r.url().endsWith("/schedules/" + first.id + "/run"));
  await schedule(first.id).getByRole("button", { name: "Run now" }).click();
  const job = await (await current).json();
  const saved = page.locator("#run-" + job.id);
  await saved.getByText("completed", exact).waitFor();
  await page.getByRole("link", { name: "Activity", exact: true }).click();
  const activityFilter = page.getByRole("searchbox", { name: "Filter recent runs" });
  await activityFilter.fill("background");
  const latest = page.locator("#run-list > li").first();
  await latest.getByText("Inspect trace").click();
  await latest.getByRole("button", { name: "View result" }).click();
  await latest.getByText("View details", exact).filter({visible:true}).click();
  await latest.getByText(first.name.slice(-5), exact).waitFor();
  await latest.getByRole("link", { name: "Open scheduled run" }).click();
  await saved.getByRole("button", { expanded: true }).waitFor();
  assert.equal(new URL(page.url()).searchParams.get("run"), job.id);
  await page.goBack();
  assert.equal(await activityFilter.inputValue(), "background");

  const remote = {
    id: "remote_fixture",
    url: "https://fixture.invalid/mcp",
    oauth: false,
    tools: [{
      name: "echo", description: "Echo remote arguments.", inputSchema: {
        type: "object", required: ["count"], additionalProperties: false,
        properties: { count: { title: "Count", type: "integer", default: 0 } },
      },
    }],
  };
  await page.route("**/api/remote", route => route.fulfill({ json: [remote] }));
  const remoteResult = { structuredContent: { count: 0 }, total: 42, isError: true, label: "0", enabled: "false", quoted: '"0"' };
  await page.route("**/api/remote/remote_fixture/tools/echo", route =>
    route.fulfill({ json: remoteResult }));
  await page.getByRole("link", { name: "Connections", ...exact }).click();
  await page.getByRole("link", { name: "Integrations", ...exact }).click();
  await button(remote.url).click();
  assert.equal(await field("Count").inputValue(), "0");
  const remoteCall = page.waitForRequest(request => request.url().endsWith("/remote_fixture/tools/echo"));
  await button("Run remote tool").click();
  assert.deepEqual((await remoteCall).postDataJSON(), { count: 0 });
  const response = page.getByRole("region", { name: "Remote tool result" });
  await response.getByText("Tool response", exact).waitFor();
  await response.getByText("42", exact).waitFor();
  await response.getByText("View details", exact).click();
  await response.getByText("count", exact).waitFor();
  await response.getByText("0", exact).waitFor();
  await response.getByText('"0"', exact).waitFor();
  await response.getByText('"false"', exact).waitFor();
  await response.getByText(JSON.stringify(remoteResult.quoted), exact).waitFor();
  await response.getByText("JSON response", exact).click();
  assert.deepEqual(JSON.parse(await page.locator("#remote-result").textContent()), remoteResult);
  await page.locator("#remote-result").getByText(/"count": 0/).waitFor();
  assert.deepEqual(errors, []);
  console.log(`PASS Chromium ${browser.version()} clean profile at 390px. Authored and deployed a native app, ran and scheduled typed inputs, saw server schema rejection, ran raw JSON fallback, and sent typed arguments to a remote MCP connector API fixture.`);
} finally {
  await browser?.close();
  daemon.kill();
  await exited;
  await rm(profile, { force: true, recursive: true });
}
