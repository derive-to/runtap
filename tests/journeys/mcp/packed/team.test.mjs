import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";
import { join } from "node:path";
import { hold } from "../../../fixtures/dashboard-stability.mjs";
async function invite(page, browser, origin) {
  await page.getByLabel("Name", { exact: true }).fill("Mira");
  await page.getByRole("button", { name: "Create invitation" }).click();
  const invite = await page
    .locator("#invite-link")
    .filter({ hasText: /^http:/ })
    .innerText();
  const member = await browser.newPage({ viewport: { width: 390, height: 844 } });
  member.setDefaultTimeout(7500);
  await member.goto(invite);
  for (const name of ["Accept invitation", "Continue to sign in", "Sign in"])
    await member.getByRole("button", { name, exact: true }).click();
  await member.locator("#install-ledger").waitFor();
  const { subject } = await (await member.request.get(origin + "/api/session")).json();

  return { member, subject };
}

workspace("Share an integration", async ({ page, url, api, browser, out, capture, install }) => {
  const { origin } = url;
  await page.goto(url.href);
  await page.getByText("Install Ledger", { exact: true }).waitFor();
  const go = async (path) => {
    await page.goto(origin + path);
    await page.waitForLoadState("networkidle");
    await page.setViewportSize({ width: 1366, height: 900 });
  };
  install("github", "github-eng");
  await go("/apps");
  const home = page.getByRole("region", { name: "Your integrations" });
  await home.getByText("GitHub", { exact: true }).waitFor();
  assert.equal(await page.locator("#app-list li").count(), 0);
  assert.equal(await page.getByRole("button", { name: "Install Ledger" }).count(), 0);
  const connections = home.getByRole("link", { name: /GitHub.*1 integration/ });
  assert.equal(await connections.count(), 1);
  assert.equal(await connections.getAttribute("href"), "/accounts");
  await home.getByRole("link", { name: "Connect an agent" }).waitFor();
  await capture("integration-only");
  await page.getByText("New app", { exact: true }).press("Enter");
  await page.getByRole("button", { name: "Install Ledger" }).waitFor();
  await page.getByRole("button", { name: "Copy prompt" }).waitFor();
  const grant = await api("mcp/stdio-grants", { tools: [{ app: "github-eng", tool: "get_public_repository" }] });
  await go("/apps");
  await home.getByRole("link", { name: "Manage agent access" }).waitFor();
  assert.equal(await home.getByRole("link", { name: "Connect an agent" }).count(), 0);
  assert.equal(await home.getByRole("link", { name: "View activity" }).getAttribute("href"), "/activity");
  await capture("integration-agent");
  await api("mcp/grants/" + grant.id, undefined, "DELETE");
  console.log("PASS integration-only home recognizes scoped access. Activity and permissions are primary, creating an app is optional.");
  const app = "project";
  const files = {
    "app.ts": `import {defineApp} from '@runtap/sdk'; export default defineApp({
  name:"Project brief",accounts:{mine:{scope:"personal",origin:"https://personal.example.com"},team:{scope:"app",origin:"https://shared.example.com"}},
  tools:{status:{readOnly:true,network:{accounts:["team"]},input:{type:"object"},run(){return {phase:"Review"}}},mixed:{network:{accounts:["mine","team"]},input:{type:"object"},run(){return {ok:true}}}}
})`,
  };
  await api("apps", { id: app });
  const saved = await api(
    "apps/project/source",
    { files: Object.entries(files).map(([path, value]) => ({ path, base64: Buffer.from(value).toString("base64") })) },
    "PUT",
  );
  await api("apps/project/deploy", { revision: saved.revision });

  await go("/apps");
  await page.locator("#app-list li").first().waitFor();
  assert.equal(await page.locator("#app-list li").count(), 1);
  assert.match(await page.locator("#app-list").innerText(), /project/i);
  console.log("PASS authored tools remain in Apps");
  await go("/workspace");
  const { member, subject } = await invite(page, browser, origin);
  await api("apps/github-eng/members/" + subject, { role: "user" }, "PUT");
  await member.goto(origin + "/apps");
  const start = member.getByRole("region", { name: "Your integrations" });
  await start.getByRole("link", { name: /GitHub.*1 integration/ }).waitFor();
  await member.getByText("New app", { exact: true }).click();
  assert.equal(await member.getByRole("button", { name: /Copy prompt/ }).count(), 1);
  assert.equal(await member.getByRole("searchbox", { name: "Find an integration" }).count(), 0);
  await member.screenshot({ path: join(out, "member-first-app.png"), fullPage: true });
  await start.getByRole("link", { name: "Connect an agent", exact: true }).press("Enter");
  await member.getByRole("button", { name: "Connect Codex", exact: true }).waitFor();
  console.log("PASS a member with only a shared integration can start agent setup from Apps");
  await member.goto(origin + "/accounts");
  const github = member.getByRole("list", { name: "Installed integrations" }).getByRole("link", { name: /github/i });
  const symbol = async loc => loc.locator("svg path").evaluateAll(nodes => nodes.map(node => node.getAttribute("d")));
  await github.waitFor();
  await member.waitForLoadState("networkidle");
  await member.screenshot({ path: join(out, "member-integrations.png") });
  const listedIcon = await symbol(github);
  await hold(member, "**/api/apps/github-eng/manifest", () => github.click(), async () => {
    assert.equal(await member.locator('[data-app-view="tools"][aria-pressed="true"]').count(), 0);
  });
  await member.locator('[data-app-view="access"][aria-pressed="true"]').waitFor();
  await member.getByRole("heading", { name: "GitHub", exact: true }).waitFor();
  const [item] = await (await member.request.get(origin + "/api/apps")).json();
  assert.equal(item.integration, true);
  assert.equal(item.editable, false);
  assert.equal(item.catalog, undefined);
  assert.equal(await member.getByRole("button", { name: "Deployments" }).count(), 0);
  await member.waitForLoadState("networkidle");
  await member.screenshot({ path: join(out, "member.png") });
  const feed = await (await member.request.get(origin + "/api/catalog?feed=local")).json();
  const actual = feed.find(entry => entry.id === "github").icon.paths.map(path => path.d);
  assert.ok(actual.length > 0);
  assert.deepEqual([listedIcon, await symbol(member.locator(".app-heading .switcher"))], [actual, actual]);
  assert.equal(item.instance_entry, "github");
  console.log("PASS shared alias displays the installed provider icon in Connections and the integration without exposing release details");

  const [shared] = await (await member.request.get(origin + "/api/apps?connections=true")).json();
  assert.equal(shared.catalog, undefined);
  await member.goto(origin + "/catalog");
  await member.getByRole("searchbox", { name: "Search catalog" }).pressSequentially("github.get_issue");
  const task = member.getByRole("link", { name: "Get issue · github-eng", exact: true });
  await task.waitFor();
  assert.equal(await member.getByRole("button", { name: "Install GitHub", exact: true }).count(), 0);
  await member.getByLabel("Install options for GitHub").press("Enter");
  await member.getByText("github-eng · Shared with you", { exact: true }).waitFor();
  assert.equal(await member.getByRole("button", { name: "Review update" }).count(), 0);
  await task.press("Enter");
  assert.equal(await member.getByLabel("Tool", { exact: true }).inputValue(), "get_issue");
  assert.equal(new URL(member.url()).searchParams.get("app"), "github-eng");
  console.log("PASS catalog lookup opens an existing shared GitHub tool by keyboard without release or update controls");

  await api("apps/github-eng/members/" + subject, { role: null }, "PUT");
  await member.getByText(/no longer have access/i).waitFor({ timeout: 15000 });
  assert.equal(await member.locator("#app-workspace").count(), 0);
  console.log("PASS shared integration opens, private catalog metadata absent, no editing, revocation closes it");

  const role = "apps/project/members/" + subject;
  await api(role, { role: "editor" }, "PUT");
  await member.goto(origin + "/apps?app=project&view=access&tool=mixed");
  const purposes = member.getByLabel("Account purpose", { exact: true });
  assert.equal(await purposes.inputValue(), "");
  assert.equal(await member.locator("#link-account").count(), 0);
  await purposes.selectOption("team");
  await member.getByRole("heading", { name: "Shared account" }).waitFor();
  const setup = origin + "/apps?app=project&view=access&tool=status";
  await member.goto(setup);
  assert.equal(await member.getByLabel("Account purpose").inputValue(), "team");
  await api(role, { role: "user" }, "PUT");
  await member.reload();
  await member.getByText(/Ask an app editor to check the shared account/).waitFor();
  assert.equal(await member.locator("#link-account").count(), 0);
  await member.getByRole("button", { name: "View other accounts" }).press("Enter");
  await member.getByRole("heading", { name: "Personal account" }).waitFor();
  assert.equal(new URL(member.url()).searchParams.has("tool"), false);
  await member.goto(setup + "&purpose=retired");
  await member.getByText(/This account purpose is unavailable/).waitFor();
  assert.equal(await member.locator("#link-account").count(), 0);
  console.log("PASS a shared or missing purpose never opens the member’s personal credentials by default");
});
workspace("Operate a busy workspace", async ({ page, url, api, browser, out, capture, cli }) => {
  const { origin } = url;
  await page.goto(url.href);
  await page.getByText("Install Ledger", { exact: true }).waitFor();
  await page.locator("#install-ledger").click();
  await page.getByRole("link", { name: "App details" }).click();
  await page.locator("#run-tool").waitFor();
  const app = "project";
  const files = {
    "app.ts": `import {defineApp} from '@runtap/sdk'; export default defineApp({
  name:"Project brief",accounts:{mine:{scope:"personal",origin:"https://personal.example.com"},team:{scope:"app",origin:"https://shared.example.com"}},
  tools:{status:{readOnly:true,input:{type:"object"},run(){return {phase:"Review"}}},broken:{input:{type:"object"},run(){throw new Error("Missing project")}}}
})`,
    "page.html": "<!doctype html><h1>Project brief</h1><p>Next milestone · Review the weekly report</p>",
  };
  await api("apps", { id: app });
  const saved = await api(
    "apps/project/source",
    { files: Object.entries(files).map(([path, value]) => ({ path, base64: Buffer.from(value).toString("base64") })) },
    "PUT",
  );
  await api("apps/project/deploy", { revision: saved.revision });
  console.log("PASS custom app deployed");
  for (let i = 0; i < 44; i++)
    await api("apps/ledger/schedules", {
      run_as: "personal",
      tool: "record",
      input: { message: "Reminder " + i },
      cron: { expression: i === 43 ? "0 9 * * MON" : i + " 10 * * FRI", timezone: "UTC" },
    });
  const scheduled = await api("apps/ledger/jobs", {
    run_as: "personal",
    tool: "record",
    input: { message: "Send out monthly report" },
    due_at: Date.now() + 3600000,
    approval_required: true,
  });
  assert.equal(scheduled.state, "awaiting_approval");
  for (let i = 0; i < 6; i++)
    cli("app", "call", "ledger", "record", "--input", JSON.stringify({ message: "Draft " + i }));
  assert.throws(() => cli("app", "call", "project", "broken", "--input", "{}"));
  const go = async (path) => {
    await page.goto(origin + path);
    await page.waitForLoadState("networkidle");
    await page.setViewportSize({ width: 1366, height: 900 });
  };
  await go("/apps");
  await capture("workspace");
  {
    await page.getByRole("link", { name: /Open (project|Project brief)/ }).click();
    await page.frameLocator("iframe").getByRole("heading", { name: "Project brief" }).waitFor();
    console.log("PASS directory launches real sandboxed page");
  }
  await go("/automations");
  await capture("all");
  {
    const search = page.getByRole("searchbox", { name: "Find a schedule" });
    await page.getByRole("button", { name: "Show more schedules" }).click();
    await search.fill("Mon at 09");
    const pauseButton = page.getByRole("button", { name: /^Pause / });
    await page.keyboard.press("Tab");
    await pauseButton.focus();
    const outline = await pauseButton.evaluate((e) => [
      e.matches(":focus-visible"),
      getComputedStyle(e).outlineStyle,
      getComputedStyle(e).outlineWidth,
    ]);
    console.log("Keyboard focus on pause", outline);
    assert.ok(outline[0] && outline[1] !== "none" && parseInt(outline[2]) >= 2);
    await page.getByRole("button", { name: /^Pause / }).click();
    await page.getByRole("button", { name: /^Resume / }).waitFor();
    await go("/automations");
    await page.getByLabel("Automation status").selectOption("paused");
    await capture("paused");
    await page.getByRole("button", { name: /^Resume / }).click();
    await page.getByText("No matching automations.", { exact: false }).waitFor();
    console.log("PASS 44 recurring schedules, search, pause, reload, paused filter, resume");
  }
  await go("/activity");
  await capture("history");
  {
    await page.getByLabel("Run outcome").selectOption("failed");
    await page.getByText("project.broken", { exact: true }).click();
    await capture("failed");
    assert.equal(await page.getByText("ledger.record", { exact: true }).count(), 0);
    console.log("PASS failed run isolated and inspected");
  }
  await go("/connection?view=approvals");
  await capture("inbox");
  {
    await page.getByRole("link", { name: /ledger.record/ }).click();
    const job = page.locator("#run-" + scheduled.id);
    await job.getByRole("button", { name: "Review run input" }).click();
    await job.getByText("Send out monthly report", { exact: false }).waitFor();
    console.log("PASS one-off review opens exact payload");
  }
  await go("/workspace");
  const { member, subject } = await invite(page, browser, origin);
  await api("apps/project/members/" + subject, { role: "user" }, "PUT");
  await member.goto(origin + "/accounts");
  await member.waitForLoadState("networkidle");
  await member.screenshot({ path: join(out, "member-390.png") });
  {
    const services = await (await member.request.get(origin + "/api/apps?connections=true")).json();
    assert.deepEqual(services.find((x) => x.id === app).connection, { total: 1, linked: 0, reconnect: 0 });
    const pending = await (await member.request.get(origin + "/api/mcp/pending")).json();
    assert.deepEqual(pending, { subject, jobs: [], requests: [], tools: 0 });
    await hold(member, "**/api/apps/project/manifest",
      () => member.getByRole("link", { name: "Connect account", exact: true }).click(), async () => {
        assert.equal(await member.locator('[data-app-view="tools"][aria-pressed="true"]').count(), 0);
        await member.getByRole("status", { name: "Loading accounts…" }).waitFor();
      });
    await member.waitForURL(/app=project&view=access/);
    await member.getByRole("heading", { name: "Personal account" }).waitFor();
    console.log("PASS shared app connection for member, private slot only and zero leaked requests");
  }
});
