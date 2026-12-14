import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";
import { writeFileSync } from "node:fs";

workspace("Find a service", async ({ page, url, button, capture }) => {
  const requests = [];
  page.on("request", (r) => requests.push([r.method(), new URL(r.url()).pathname]));
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  for (const width of [320, 390, 1366]) {
    await page.setViewportSize({ width, height: 844 });
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
  }
  await page
    .getByRole("link", { name: /^GitHub/ })
    .first()
    .press("Enter");
  await button("Install GitHub").waitFor();
  await page.getByText("Public requests", { exact: false }).first().waitFor();
  assert.equal(requests.filter(([m, path]) => m == "POST" && path == "/api/catalog/install").length, 0);
  console.log("PASS GitHub access review in one action, zero installations");
  await capture("review");
  await button("Catalog").click();
  await button("Install GitHub").waitFor();
  await page.goto(url.origin + "/apps");
  const find = page.getByRole("searchbox", { name: "Find an integration" });
  await find.fill("pull requests");
  {
    await page
      .getByRole("link", { name: /^GitHub/ })
      .first()
      .waitFor();
    await page
      .getByRole("link", { name: /^GitHub/ })
      .first()
      .click();
    await button("Install GitHub").waitFor();
  }
  console.log("PASS capability search");
  requests.length = 0;
  await page.goto(url.origin + "/connection");
  await button("Connect Codex").waitFor();
  await page.waitForLoadState("networkidle");
  const calls = requests.filter(([m, path]) => ["/api/apps", "/api/remote"].includes(path));
  assert.equal(calls.length, 0);
  console.log("PASS agent setup unused inventory calls", calls.length);
  await button("Scoped tokens").press("Enter");
  await page.waitForLoadState("networkidle");
  assert.equal(requests.filter(([m, path]) => ["/api/apps", "/api/remote"].includes(path)).length, 2);
  console.log("PASS inventories loaded once by scoped setup");
});

workspace("Follow a catalog task", async ({ page, url, button, capture }) => {
  await page.goto(url.href);
  await page.setViewportSize({ width: 390, height: 844 });
  const find = page.getByRole("searchbox", { name: "Find an integration" });
  await find.waitFor();
  const calls = [];
  page.on("request", (request) => {
    if (request.method() === "POST") calls.push(new URL(request.url()).pathname);
  });
  await find.fill("GitHub public repository");
  await page.getByRole("link", { name: /GitHub.*public repository/i }).press("Enter");
  await button("Install GitHub").waitFor();
  assert.equal(new URL(page.url()).searchParams.get("tool"), "get_public_repository");
  await page.getByText("Get public repository", { exact: true }).waitFor();
  assert.deepEqual(calls, ["/api/catalog/inspect"]);
  await button("Install GitHub").press("Enter");
  await page.getByRole("heading", { name: "GitHub", exact: true }).waitFor();
  assert.equal(await button("Tools").getAttribute("aria-pressed"), "true");
  const tool = page.getByLabel("Tool", { exact: true });
  assert.equal(await tool.inputValue(), "get_public_repository");
  assert.equal(new URL(page.url()).searchParams.get("tool"), "get_public_repository");
  assert.equal(await button("Connect account").count(), 0);
  await capture("public-tool");

  const owner = page.getByRole("textbox", { name: "Repository owner", exact: true });
  await owner.fill("rust-lang");
  await tool.selectOption("get_repository");
  assert.equal(await owner.inputValue(), "");
  await owner.fill("other-owner");
  await button("Connect account").click();
  await page.getByLabel("Provider access token", { exact: true }).waitFor();
  assert.equal(new URL(page.url()).searchParams.get("tool"), "get_repository");
  await button("Tools").click();
  assert.equal(await owner.inputValue(), "other-owner");
  await tool.selectOption("get_public_repository");
  assert.equal(await owner.inputValue(), "rust-lang");
  assert(!page.url().includes("rust-lang"));

  await page.goto(url.origin + "/catalog");
  const search = page.getByRole("searchbox", { name: "Search catalog" });
  await search.fill("issue");
  const github = page.getByRole("listitem").filter({ has: page.getByRole("heading", { name: "GitHub" }) });
  await github.getByRole("link", { name: "Open github", exact: true }).click();
  await button("Overview").waitFor();
  assert.equal(await button("Overview").getAttribute("aria-pressed"), "true");
  await page.goto(url.origin + "/catalog");
  await search.fill("get repository GitHub");
  await github.getByRole("link", { name: "Get repository · github", exact: true }).waitFor();
  await search.fill("github.get_issue");
  await github.getByRole("link", { name: "Get issue · github", exact: true }).press("Enter");
  assert.equal(await tool.inputValue(), "get_issue");
  await page.reload();
  assert.equal(await tool.inputValue(), "get_issue");

  await page.goto(url.origin + "/apps?app=github&view=tools&tool=absent");
  await page.getByText(/tool is unavailable/i).waitFor();
  assert.equal(await button("Run tool").count(), 0);
  assert.deepEqual(calls, ["/api/catalog/inspect", "/api/catalog/install"]);

  await page.goto(url.origin + "/catalog");
  await search.fill("insert a row");
  await page.getByText("insert_row", { exact: true }).waitFor();
  await search.fill("notion.get_page");
  await button("Install Notion").click();
  await page.getByText("Get page", { exact: true }).waitFor();
  await page.locator("#install-catalog").getByRole("button", { name: "Install Notion" }).click();
  assert.equal(await tool.inputValue(), "get_page");
  assert.equal(await button("Check account links").count(), 0);
  await button("Connect account").click();
  const setup = page.locator("#link-account");
  await setup.getByRole("heading", { name: "Personal account", exact: true }).waitFor();
  await setup.getByText("https://api.notion.com", { exact: true }).waitFor();
  assert.equal(await button("Overview").getAttribute("aria-pressed"), "true");
  await button("Tools").click();
  assert.equal(await tool.inputValue(), "get_page");
  assert.deepEqual(calls, ["/api/catalog/inspect", "/api/catalog/install", "/api/catalog/inspect", "/api/catalog/install"]);
});

workspace("Write a note", async ({ page, url, button }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.waitForLoadState("networkidle");

  await page.setViewportSize({ width: 390, height: 844 });
  await button("Install Ledger").press("Enter");
  await page.getByRole("link", { name: "Open app page" }).click();
  const frame = page.frameLocator('iframe[title="App page"]');
  await frame.getByText("No notes yet.").waitFor();
  const message = "Check Monday’s GitHub digest";
  await frame.getByLabel("New note").fill(message);
  await frame.getByRole("button", { name: "Save note" }).click();
  await frame.getByText("Note saved.").waitFor();
  await page.reload();
  await frame.getByText(message).waitFor();
  assert.equal(await frame.getByRole("listitem").count(), 1);
  console.log("PASS first visit Ledger to app page, saved one note, reloaded and read back on mobile");
});

workspace("Browse a populated workspace", async ({ page, url, button, capture, install, cli, home }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await capture("start");
  await button("Install Ledger").press("Enter");
  await page.locator("#run-tool").waitFor();
  for (const message of ["Ship the weekly changelog", "Check billing export on Monday", "Invite design to the beta"])
    cli("app", "call", "ledger", "record", "--input", JSON.stringify({ message }));
  await page.locator("#run-tool").getByLabel("Tool", { exact: true }).selectOption("list");
  await button("Run tool").click();
  await page.getByRole("heading", { name: "Run completed" }).waitFor();
  await capture("result");
  for (const id of ["github", "gmail", "slack"]) install(id);
  writeFileSync(
    home + "/weekly.json",
    JSON.stringify({
      run_as: "personal",
      cron: { expression: "0 9 * * MON", timezone: "UTC" },
      steps: [
        { tool: "record", input: { message: "Monday digest" } },
        { tool: "list", input: {} },
      ],
    }),
  );
  cli("app", "workflow", "ledger", "--plan", "weekly.json");
  for (const [n, path] of Object.entries({
    apps: "apps",
    catalog: "catalog",
    activity: "activity",
    automations: "automations",
    accounts: "accounts",
    connection: "connection",
    members: "connection?view=members",
    access: "apps?app=github&view=access",
    runs: "apps?app=ledger&view=runs",
    deploy: "apps?app=ledger&view=deployments",
    github: "apps?app=github",
  })) {
    await page.goto(url.origin + "/" + path);
    await page.waitForLoadState("networkidle");
    await capture(n);
    if (n === "apps") {
      if ((await page.locator("#app-list li").count()) !== 1 || !(await button("ledger").isVisible()))
        throw Error("Apps not separated");
    }
    if (n === "accounts") {
      for (const width of [320, 390, 1366]) {
        await page.setViewportSize({ width, height: 844 });
        const list = page.getByRole("list", { name: "Installed integrations" });
        const github = list.getByRole("link", { name: "GitHub", exact: true });
        const heading = page.getByRole("heading", { name: "Installed integrations", exact: true });
        await github.waitFor();
        if (
          (await list.getByRole("listitem").count()) !== 3 ||
          !(await heading.isVisible()) ||
          (await github.getAttribute("aria-describedby")) !== (await heading.getAttribute("id")) ||
          (await page.evaluate(() => document.documentElement.scrollWidth)) > width
        )
          throw Error("Missing GitHub status / overflow");
        console.log("PASS visible and described installed status", width);
      }
    }
    if (n === "github") {
      const select = page.getByLabel("Switch integration");
      if ((await select.locator("option").count()) !== 3) throw Error("switcher mixed");
      await select.selectOption("slack");
      await page.getByRole("heading", { name: "Slack", exact: true }).waitFor();
      if (!(await page.getByRole("link", { name: "Integrations", exact: true }).getAttribute("aria-current")))
        throw Error("context lost");
      console.log("PASS switch integration excludes apps and retains context");
    }
  }
});

workspace("Configure a desktop agent", async ({ page, url, button, capture, install }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await capture("start");

  for (const id of ["github", "gmail", "slack"]) install(id);

  const requests = [];
  page.on("request", (r) => {
    if (r.method() === "POST" && r.url().endsWith("stdio-grants")) requests.push(r.postDataJSON());
  });
  await page.goto(url.origin + "/apps?app=github&view=access");
  await page.locator("#link-account").waitFor();
  assert.equal(await page.locator("#slot-name").count(), 0);
  await capture("github-access");

  await page.setViewportSize({ width: 320, height: 760 });
  await page.goto(url.origin + "/apps?app=github");
  await button("Get public repository").waitFor();
  assert.equal(await button("Overview").getAttribute("aria-pressed"), "true");
  assert.equal(await button("Run tool").count(), 0);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320);
  await button("Get public repository").press("Enter");
  const tool = page.getByLabel("Tool", {exact: true});
  await tool.waitFor();
  assert.equal(await tool.inputValue(), "get_public_repository");
  assert.equal(await button("Connect account").count(), 0);
  await tool.selectOption("get_repository");
  const owner = page.getByRole("textbox", { name: "Repository owner", exact: true });
  await owner.fill("rust-lang");
  await button("Connect account").click();
  await page.getByLabel("Provider access token", {exact:true}).waitFor();
  await button("Tools").click();
  assert.equal(await owner.inputValue(), "rust-lang");
  assert.equal(await tool.inputValue(), "get_repository");
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), 320);
  await page.setViewportSize({ width: 1366, height: 900 });

  await page.goto(url.origin + "/apps?app=slack");
  await button("Tools").click();
  await tool.selectOption("get_conversation");
  await button("Connect account").click();
  const purpose = page.getByLabel("Account purpose", {exact:true});
  await purpose.waitFor();
  assert.equal(await purpose.inputValue(), "slack");
  assert.equal(new URL(page.url()).searchParams.get("purpose"), "slack");
  await page.reload();
  await purpose.waitFor();
  assert.equal(await purpose.inputValue(), "slack");
  await button("Tools").click();
  await tool.selectOption("post_message");
  await button("Connect account").click();
  await purpose.waitFor();
  assert.equal(await purpose.inputValue(), "publishing");
  await page.getByRole("heading", { name: "Shared account", exact: true }).waitFor();
  await page.getByText(/Publishing requests chat:write /).waitFor();
  assert.equal(await page.locator("#custom-oauth-target, #custom-oauth-client").count(), 0);
  await button("Copy callback URL").waitFor();
  console.log("PASS Public GitHub without a credential, private input survives setup, Slack setup follows the selected tool.");
  await page.goto(url.origin + "/connection");
  await button("Connect Claude Desktop").click();
  await page.getByRole("heading", { name: "Claude Desktop setup" }).waitFor();
  await capture("desktop");
  assert.equal(requests.length, 0);
  const direct = button("Create 12-hour connection");
  await direct.press("Enter");
  await page.getByRole("heading", { name: "Claude Desktop settings" }).waitFor();
  assert.equal(await page.locator(".formats").count(), 0);

  assert.equal(requests.length, 1);
  assert.deepEqual(requests[0], {
    workspace: true,
    tools: [],
    permissions: { schedule: false, read: false, subscribe: false },
  });
  assert(await page.locator("#agent-client-result h3").evaluate((e) => e === document.activeElement));
  await capture("settings");
  assert(!(await page.getByRole("textbox", { name: "Client settings", exact: true }).isVisible()));
  await page.evaluate(() =>
    Object.defineProperty(navigator, "clipboard", {
      value: {
        writeText: async () => {
          throw new Error("blocked");
        },
      },
    }),
  );
  await button("Copy client settings").click();
  await page.getByText("Clipboard unavailable. Use Show settings to copy them manually.").waitFor();
  await page.getByText("Show settings", { exact: true }).press("Enter");
  await page.getByRole("textbox", { name: "Client settings", exact: true }).waitFor();
  await page.keyboard.press("Tab");
  assert(
    await page
      .getByRole("textbox", { name: "Client settings", exact: true })
      .evaluate((e) => e === document.activeElement && e.selectionStart === 0 && e.selectionEnd === e.value.length),
  );
  const settings = JSON.parse(await page.getByRole("textbox", { name: "Client settings", exact: true }).inputValue());
  assert.deepEqual(Object.values(settings.mcpServers.runtap.env), ["<scoped token>"]);
  await button("Copy token").click();
  await page.getByText("Clipboard unavailable. Use Show token to copy it manually.").waitFor();
  assert(!(await page.locator("#agent-client-result textarea[aria-label=Token]").isVisible()));
  console.log("PASS manual settings fallback, token hidden");
  await button("Dismiss credentials").click();
  console.log("Dismiss focus", await page.evaluate(() => document.activeElement.innerText.slice(0, 55)));
  assert(await button("Connect Claude Desktop").evaluate((e) => e === document.activeElement));
  {
    await button("Scoped tokens").click();
    await button("Connect agent over stdio").click();
    await button("MCP JSON").waitFor();
    assert.equal(await button("MCP JSON").getAttribute("aria-pressed"), "true");
    console.log("PASS direct setup, focus and generic format");
  }
});

workspace("Configure an HTTP agent", async ({ page, url, button, capture }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await capture("start");

  await page.setViewportSize({ width: 320, height: 844 });
  await page.goto(url.origin + "/catalog");
  await button("Sample apps").click();
  const mark = button("Runtap catalog").locator("img");
  await mark.waitFor();
  await mark.evaluate((e) => e.decode());
  assert(await mark.evaluate((e) => e.alt === "" && e.naturalWidth > 0));
  await button("Runtap catalog").press("Enter");
  await button("Sample apps").waitFor();
  console.log("PASS 320px built-in examples to branded Runtap catalog, keyboard");
  await page.goto(url.origin + "/connection");
  await button("Scoped tokens").click();
  await button("Connect agent over HTTP").click();
  await button("MCP JSON").waitFor();
  assert.equal(await button("Claude Desktop").count(), 0);
  assert.equal(await page.locator(".formats img").count(), 3);
  for (const name of ["Codex", "Claude Code", "MCP JSON"]) {
    await button(name).press("Enter");
    assert.equal(await button(name).getAttribute("aria-pressed"), "true");
    await button(name)
      .locator("img")
      .evaluate((e) => e.decode());
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }
  console.log("PASS 320px HTTP setting formats, labels, keyboard and logo decoding");
});
