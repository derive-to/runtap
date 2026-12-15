import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";
import { writeFileSync } from "node:fs";

workspace("Icon fallbacks", async ({ page, url, button, install }) => {
  const checkIcon = async (container, size) => {
    const icon = container.locator("span[aria-hidden=true] svg, :scope.brand > svg[aria-hidden=true]").first();
    await icon.waitFor({ timeout: 5000 });
    assert(await icon.evaluate(node => node.getBBox().width > 0 && node.getBBox().height > 0));
    assert.equal((await icon.boundingBox()).width, size);
  };
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.route("**/assets/codex-color-*.svg", route => route.abort());
  await page.goto(url.origin + "/connection");
  const codex = button("Connect Codex");
  await checkIcon(codex, 24);
  await codex.click();
  await checkIcon(page.getByRole("dialog"), 24);

  const feed = "**/api/catalog?feed=local";
  await page.route(feed, async route => {
    const response = await route.fetch();
    const entries = await response.json();
    delete entries.find(entry => entry.id === "github").icon;
    entries.find(entry => entry.id === "gmail").icon.paths = [{ fill: "#111111", d: "M0 0" }];
    await route.fulfill({ response, json: entries });
  });
  await page.goto(url.origin + "/catalog");
  for (const name of ["GitHub", "Gmail"]) {
    const item = page.locator(".catalog-item").filter({ has: page.getByRole("heading", { name, exact: true }) });
    await checkIcon(item, 20);
  }
  install("github");
  await page.route(feed, route => route.fulfill({ json: [] }));
  await page.goto(url.origin + "/accounts");
  const github = page.getByRole("link", { name: /github/i });
  await checkIcon(github, 16);
  await github.click();
  await checkIcon(page.locator(".app-heading .switcher"), 16);

  await page.unroute(feed);
  await page.route("**/api/catalog", async route => {
    const response = await route.fetch();
    const entries = await response.json();
    delete entries.find(entry => entry.onboarding).icon;
    await route.fulfill({ response, json: entries });
  });
  await page.goto(url.origin + "/apps");
  await page.getByText("New app", { exact: true }).press("Enter");
  await checkIcon(page.getByRole("region", { name: "Sample app" }), 20);
  await button("Install Ledger").click();
  await page.getByRole("link", { name: "App details" }).waitFor();
  await checkIcon(page.getByRole("link", { name: "Runtap apps" }), 24);
});

workspace("Find and use an integration from Connections", async ({ page, url, button, capture, install }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.getByRole("link", { name: "Connections", exact: true }).click();
  const integrations = page.getByRole("link", { name: "Integrations", exact: true });
  const calls = [];
  page.on("request", r => {
    const path = new URL(r.url()).pathname;
    if (path === "/api/catalog" || path === "/api/apps") calls.push(path);
  });
  await integrations.click();
  const search = page.getByRole("searchbox", { name: "Search catalog" });
  await search.waitFor();
  const titles = page.locator("#catalog-list h2");
  await button("Install GitHub").waitFor();
  assert.deepEqual((await titles.allTextContents()).slice(0, 3), ["GitHub", "Slack", "Gmail"]);
  const review = button("Install GitHub");
  assert.equal((await review.innerText()).trim(), "Review and install");
  await capture("first-integrations", { fullPage: true });
  await search.fill("Team chat");
  assert.deepEqual(await titles.allTextContents(), ["Discord", "Slack", "Telegram"]);
  assert.deepEqual(calls.sort(), ["/api/apps", "/api/catalog"]);
  install("github");
  install("slack");
  calls.length = 0;
  await page.reload();
  const list = page.getByRole("list", { name: "Installed integrations" });
  const publicRead = list.getByRole("link", { name: "Get public repository", exact: true });
  await publicRead.waitFor();
  await page.waitForLoadState("networkidle");
  await capture("returning-integrations", { fullPage: true });
  for (const width of [320, 390, 768, 1366]) {
    await page.setViewportSize({ width, height: 900 });
    for (const row of await list.getByRole("listitem").all()) {
      const options = await row.locator("summary").boundingBox();
      const connect = await row.getByRole("link", { name: "Connect account", exact: true }).boundingBox();
      assert(connect.x + connect.width <= options.x || connect.y >= options.y + options.height,
        "Install options must not cover the account link at " + width);
    }
  }
  assert.deepEqual(calls.sort(), ["/api/apps", "/api/catalog"]);
  assert.equal(await list.getByRole("listitem").count(), 2);
  assert.equal(await button("Install GitHub").count(), 0);
  await search.fill("Developer tools");
  assert.equal(await list.getByRole("listitem").count(), 1);
  assert.equal(await publicRead.count(), 0);
  await search.fill("github.get_public_repository");
  await list.getByRole("link", { name: "Get public repository · github" }).waitFor();
  assert.equal(await list.getByRole("link", { name: "Connect account" }).count(), 0);
  await search.fill("Files");
  assert.deepEqual(await titles.allTextContents(), ["Google Drive"]);
  assert.equal(await list.count(), 0);
  for (const phrase of ["update Slack channel", "read Slack channels"]) {
    await search.fill(phrase);
    await page.getByRole("heading", { name: "Explore Slack actions" }).waitFor();
    assert.equal(await list.count(), 0);
    assert.equal(await page.getByRole("link", { name: "Connect account" }).count(), 0);
  }
  await search.fill("send a Slack message");
  await button("Post message").press("Enter");
  await page.waitForURL(u => u.searchParams.get("tool") === "post_message");
  await page.getByRole("link", { name: "Integrations", exact: true }).click();
  await publicRead.press("Enter");
  assert.equal(await page.getByLabel("Tool", { exact: true }).inputValue(), "get_public_repository");
  await page.getByRole("textbox", { name: "Repository owner", exact: true }).waitFor();
});

workspace("Keep a suggested action on the chosen integration", async ({ page, url, button, install, capture }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  install("discord", "slack");
  install("slack", "team");
  install("slack", "news");
  await page.goto(url.origin + "/accounts");
  const search = page.getByRole("searchbox", { name: "Search catalog" });
  await search.fill("send a Slack message");
  await page.getByText("Explore Slack actions").waitFor();
  await page.getByRole("button", { name: "Post message · news", exact: true }).waitFor();
  assert.equal(await page.getByRole("button", { name: /^Post message · / }).count(), 2);
  await capture("choose-installation");
  await button("Post message · team").press("Enter");
  await page.waitForURL(u => u.searchParams.get("app") === "team" && u.searchParams.get("tool") === "post_message");
  await page.goto(url.origin + "/accounts");
  await search.fill("slack.post_message");
  await page.getByRole("link", { name: "Post message · slack", exact: true }).press("Enter");
  await page.waitForURL(u => u.searchParams.get("app") === "slack" && u.searchParams.get("tool") === "post_message");
});

workspace("Keep integration access separate from catalog and grant failures", async ({ page, url, button, install }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  install("github");
  const unavailable = route => route.fulfill({ status: 503, json: { error: "Try again later." } });
  const once = { times: 1 };
  await page.route("**/api/catalog?feed=local", unavailable, once);
  await page.route("**/api/mcp/grants", unavailable, once);
  await page.goto(url.origin + "/accounts");
  const read = page.getByRole("link", { name: "Get public repository", exact: true });
  await read.waitFor();
  await page.getByText("Access unknown", { exact: true }).waitFor();
  assert.equal(await page.getByText(/No active agent grants/).count(), 0);
  await button("Retry loading access").click();
  await page.getByText(/No active agent grants/).waitFor();
  await button("Try again").click();
  const search = page.getByRole("searchbox", { name: "Search catalog" });
  await search.fill("Slack");
  await button("Install Slack").press("Enter");
  await page.getByText("Full app declaration", { exact: true }).waitFor();
  await button("Integrations").press("Enter");
  assert.equal(await search.inputValue(), "Slack");
  assert(await button("Install Slack").evaluate(el => el === document.activeElement));
  await page.route("**/api/apps?connections=true", unavailable, once);
  await page.goto(url.origin + "/catalog?review=slack&tool=post_message");
  await button("Retry loading access").waitFor();
  assert.equal(await button("Install Slack").count(), 0);
  await button("Retry loading access").click();
  await page.getByText(/Opens Post message after installation/).waitFor();
  assert.equal(await button("Install Slack").count(), 1);
});

workspace("Refresh account access even while the catalog is loading", async ({ page, url, api, install, button }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  install("github");
  await api("accounts", { label: "Example", origin: "https://example.com", token: "fixture" });
  const catalog = Promise.withResolvers();
  await page.route("**/api/catalog?feed=local", async route => {
    await catalog.promise;
    await route.continue();
  }, { times: 1 });
  try {
    await page.goto(url.origin + "/accounts");
    const read = page.getByRole("link", { name: "Get public repository", exact: true });
    await read.waitFor();
    await button("Remove account Example").click();
    const refresh = page.waitForResponse(response => response.url().endsWith("/api/apps?connections=true"));
    await button("Remove account").click();
    assert.equal((await refresh).status(), 200);
    assert.deepEqual(await api("accounts", undefined, "GET"), []);
    assert(await read.isVisible());
  } finally {
    catalog.resolve();
  }
  await page.getByLabel("Install options for GitHub").waitFor();
});

workspace("Explore a service without guessing a write", async ({ page, url, button, capture }) => {
  const calls = [];
  page.on("request", r => {
    if (r.method() === "POST") calls.push(new URL(r.url()).pathname);
  });
  await page.goto(url.href);
  const starter = page.getByRole("searchbox", { name: "Find an integration" });
  await starter.fill("send a Slack message");
  await page.getByRole("link", { name: "Explore Slack actions" }).press("Enter");
  const search = page.getByRole("searchbox", { name: "Search catalog" });
  await button("Post message").waitFor();
  assert.equal(await search.inputValue(), "send a Slack message");
  calls.length = 0;
  for (const phrase of ["Slack and GitHub together", "slack.delete_messages", "send to Slackish"]) {
    await search.fill(phrase);
    assert.equal(await button("Post message").count(), 0);
    assert.equal(await button("Install Slack").count(), 0);
  }
  await search.fill("delete a Slack workspace");
  await page.getByRole("heading", { name: "Explore Slack actions" }).waitFor();
  await page.getByText("No exact match. Choose an action to review it.", { exact: true }).waitFor();
  assert.equal(await button("Delete workspace").count(), 0);
  await search.fill("send a Slack message");
  await capture("choose-slack", { fullPage: true });
  assert.deepEqual(calls, []);
  await button("Post message").press("Enter");
  await page.getByText("Opens Post message after installation. You’ll review the action before it runs.", { exact: true }).waitFor();
  const chosen = page.getByRole("listitem").filter({ has: page.getByText("For this task") });
  assert.equal(await chosen.count(), 1);
  await chosen.getByText("Requests chat:write", { exact: true }).waitFor();
  assert.deepEqual(calls, ["/api/catalog/inspect"]);
  await capture("review-slack", { fullPage: true });
  await button("Install Slack").click();
  await page.waitForURL(u => u.searchParams.get("tool") === "post_message");
  assert.deepEqual(calls, ["/api/catalog/inspect", "/api/catalog/install"]);
  await button("Connect account").click();
  await page.getByRole("checkbox", { name: "Post and edit messages" }).waitFor();
  assert.equal(await page.getByRole("checkbox", { checked: true }).count(), 1);
  assert(await page.getByRole("checkbox", { name: "Post and edit messages" }).isChecked());
  await page.getByText("Slack requires HTTPS.", { exact: true }).waitFor();
  await capture("slack-setup", { fullPage: true });
});

workspace("Review a Gmail search before installing", async ({ page, url, button, capture }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await page.getByRole("link", { name: "Browse catalog" }).click();
  await page.getByRole("searchbox", { name: "Search catalog" }).fill("search Gmail");
  await button("Install Gmail").click();
  await page.getByText("Full app declaration", { exact: true }).waitFor();
  const install = page.locator("#install-catalog");
  await page.getByText("Opens Search messages after installation. You decide when to run it.", { exact: true }).waitFor();
  await install.getByText("11 tools · 3 require approval", { exact: true }).click();
  await install.getByText("Search messages", { exact: true }).waitFor();
  await install.getByText("11 tools · 3 require approval", { exact: true }).click();
  assert.equal(await install.getByText(/^Related domains/).count(), 1);
  const domains = await install.getByText(/^Related domains/).innerText();
  for (const host of ["docs", "sheets", "www", "gmail", "openidconnect"]) {
    assert.ok(domains.includes("https://" + host + ".googleapis.com"));
  }
  for (const [purpose, scope] of [
    ["Read mail", "gmail.readonly"],
    ["Draft and send mail", "gmail.compose"],
    ["Change message labels", "gmail.modify"],
  ]) {
    const row = install.getByRole("listitem").filter({ has: page.getByText(purpose, { exact: true }) });
    await row.getByText("Requests https://www.googleapis.com/auth/" + scope + ", openid", { exact: true }).waitFor();
    assert.equal(await row.getByText("For this task").count(), purpose === "Read mail" ? 1 : 0);
  }
  const submit = install.getByRole("button", { name: "Install Gmail" });
  assert(await submit.evaluate(el => el.getBoundingClientRect().bottom <= innerHeight));
  await capture("gmail-review", { fullPage: true });
  await submit.press("Enter");
  await page.waitForURL(u => u.searchParams.get("tool") === "search_messages");
  await button("Connect account").click();
  assert.equal(await page.getByLabel("Account purpose", { exact: true }).inputValue(), "google");
  assert.equal(await page.getByLabel("Account purpose", { exact: true }).locator("option:checked").innerText(), "Read mail");
});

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
  const logo = await page.getByRole("heading", { name: /^GitHub/ }).locator("svg path").first().getAttribute("d");
  await capture("review");
  await button("Catalog").click();
  await button("Install GitHub").waitFor();
  const github = page.locator(".catalog-item").filter({ has: button("Install GitHub") });
  assert.equal(await github.locator("svg path").first().getAttribute("d"), logo, "Keep the provider logo after returning to the catalog");
  await button("Install Slack").click();
  await page.getByText("Full app declaration", { exact: true }).waitFor();
  assert.equal(await page.getByText("Sign in through https://slack.com/oauth/v2/authorize", { exact: true }).count(), 1);
  for (const [action, scopes] of [
    ["Read conversations", "channels:history, channels:read, groups:history, groups:read, im:history, im:read, users:read"],
    ["Post and edit messages", "chat:write"],
    ["Add reactions", "reactions:write"],
  ]) {
    const row = page.getByRole("listitem").filter({ has: page.getByText(action, { exact: true }) });
    assert.equal(await row.getByText("Requests " + scopes, { exact: true }).count(), 1, action);
  }
  await capture("slack-review", { fullPage: true });
  await button("Catalog").click();
  await page.route("**/api/catalog/inspect", async route => {
    const response = await route.fetch();
    const account = (purpose, issuer, grant, clientAuthentication = "client_secret_basic") => ({
      scope: "app", origin: "https://api.example.com", purpose,
      oauth: { issuer, grant, clientAuthentication, scopes: ["read"] },
    });
    const accounts = {
      user: account("Main", "https://one.example.com", "authorization_code"),
      other: account("Partner", "https://two.example.com", "authorization_code"),
      public: account("Public client", "https://one.example.com", "authorization_code", "none"),
      automated: account("Service", "https://one.example.com", "client_credentials"),
    };
    await route.fulfill({ response, json: { ...await response.json(), accounts } });
  }, { times: 1 });
  await button("Install Slack").click();
  await page.getByText("Full app declaration", { exact: true }).waitFor();
  for (const [label, count] of [
    ["Sign in through https://one.example.com", 2],
    ["Sign in through https://two.example.com", 1],
    ["App credentials through https://one.example.com", 1],
  ]) assert.equal(await page.getByText(label, { exact: true }).count(), count, label);
  assert.equal(requests.filter(([m, path]) => m === "POST" && path === "/api/catalog/install").length, 0);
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
  const endpoint = url.origin + "/mcp";
  const name = "runtap";
  const dialog = page.getByRole("dialog");
  const edit = dialog.locator("summary").filter({ hasText: "Edit name" });
  const server = dialog.getByRole("textbox", { name: "Server name" });
  await page.setViewportSize({ width: 360, height: 740 });
  assert.equal(await page.getByRole("button", { name: /^Connect Claude/ }).count(), 2);
  for (const [agent, command] of [
    ["Claude Code", `claude mcp add --scope user --transport http ${name} '${endpoint}' && claude mcp login ${name}`],
    ["OpenCode", `opencode mcp add ${name} --url '${endpoint}' && opencode mcp auth ${name}`],
    ["Google Antigravity", `agy mcp add ${name} '${endpoint}'`],
    ["Codex", `codex mcp add ${name} --url '${endpoint}'`],
  ]) {
    await button("Connect " + agent).press("Enter");
    await dialog.getByText(command, { exact: true }).waitFor();
    assert.equal(await dialog.getByRole("checkbox").count(), 0);
    assert.equal(await server.isVisible(), false);
    await dialog.getByText("Use a different name if this one is taken.", { exact: true }).waitFor();
    await edit.press("Enter");
    for (const [label, expected] of [
      ["Design team", "runtap-design-team"],
      [" RUNTAP-Désign__Team #2!", "runtap-design-team-2"],
      ["runtap-a' && echo $(hi)", "runtap-a-echo-hi"],
      ["abcdefghijklmnopqrstuvwxyz", "runtap-abcdefghijklmnopqrstuvwxyz"],
      ["Acme Labs Customer Deployments East", "runtap-acme-labs-customer-deployments-east"],
      ["Acme Labs Customer Deployments West", "runtap-acme-labs-customer-deployments-west"],
      ["", "runtap"],
    ]) {
      await server.fill(label);
      await dialog.getByText(command.replaceAll(name, expected), { exact: true }).waitFor();
    }
    await server.fill("! ; ()");
    assert.equal(await dialog.getByRole("alert").count(), 1);
    assert.equal(await dialog.getByRole("button", { name: "Copy command" }).count(), 0);
    assert.equal(await dialog.locator("code").count(), 0);
    await server.clear();
    await dialog.getByText(command, { exact: true }).waitFor();
    assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth));
    await page.keyboard.press("Escape");
    assert.ok(await button("Connect " + agent).evaluate(el => el === document.activeElement));
  }
  await button("Connect Cursor").click();
  const cursor = new URL(await dialog.getByRole("link", { name: "Open Cursor" }).getAttribute("href"));
  assert.equal(cursor.protocol + "//" + cursor.host + cursor.pathname,
    "cursor://anysphere.cursor-deeplink/mcp/install");
  assert.equal(cursor.searchParams.get("name"), name);
  assert.deepEqual(JSON.parse(atob(cursor.searchParams.get("config"))), { url: endpoint });
  await edit.click();
  await server.fill("東京");
  assert.equal(await dialog.getByRole("link", { name: "Open Cursor" }).count(), 0);
  await server.fill("Studio");
  const second = new URL(await dialog.getByRole("link", { name: "Open Cursor" }).getAttribute("href"));
  assert.equal(second.searchParams.get("name"), "runtap-studio");
  await dialog.getByText("Set up manually").click();
  assert.deepEqual(JSON.parse(await dialog.locator("code").last().innerText()),
    { mcpServers: { "runtap-studio": { url: endpoint } } });
  await button("Close").click();
  await button("Connect VS Code").click();
  const vscode = new URL(await dialog.getByRole("link", { name: "Open VS Code" }).getAttribute("href"));
  assert.equal(vscode.protocol + vscode.pathname, "vscode:mcp/install");
  assert.deepEqual(JSON.parse(decodeURIComponent(vscode.search.slice(1))), { name, type: "http", url: endpoint });
  await dialog.getByText(/choose Allow/).waitFor();
  await edit.click();
  await server.fill("runtap-local");
  const link = new URL(await dialog.getByRole("link", { name: "Open VS Code" }).getAttribute("href"));
  assert.deepEqual(JSON.parse(decodeURIComponent(link.search.slice(1))), { name: "runtap-local", type: "http", url: endpoint });
  await dialog.getByText("Set up manually").click();
  await dialog.getByText(/runtap-local.*Copilot Global/).waitFor();
  await button("Close").click();
  await button("Connect ChatGPT").click();
  await dialog.getByText(/ChatGPT can’t reach/).waitFor();
  assert.equal(await dialog.getByRole("button", { name: /Copy/ }).count(), 0);
  await button("Close").click();
  await button("Connect Other MCP clients").click();
  await dialog.getByText(endpoint, { exact: true }).waitFor();
  await button("Close").click();
  assert.equal(requests.filter(([method]) => method === "POST").length, 0);
  console.log("PASS local agent choices, exact install links and keyboard navigation without issuing credentials");
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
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
  await page.getByRole("link", { name: "App details" }).waitFor();
  const frame = page.frameLocator('iframe[title="App page"]');
  await frame.getByText("No notes yet.").waitFor();
  const message = "Check Monday’s GitHub digest";
  await frame.getByLabel("New note").fill(message);
  await frame.getByRole("button", { name: "Save note" }).click();
  await frame.getByText("Note saved.").waitFor();
  await page.reload();
  await frame.getByText(message).waitFor();
  assert.equal(await frame.getByRole("listitem").count(), 1);
  await page.getByRole("link", { name: "Runtap apps" }).click();
  const launch = page.getByRole("link", { name: "Open ledger", exact: true });
  await launch.getByText("ledger", { exact: true }).click();
  await frame.getByText(message).waitFor();
  await page.getByRole("link", { name: "App details" }).press("Enter");
  await page.locator("#run-tool").waitFor();
  await page.getByRole("link", { name: "Open app page" }).click();
  await frame.getByText(message).waitFor();
  console.log("PASS first visit Ledger to app page, saved one note, reloaded and read back on mobile");
});

workspace("Browse a populated workspace", async ({ page, url, button, capture, install, cli, home }) => {
  await page.goto(url.href);
  await button("Install Ledger").waitFor();
  await capture("start");
  await button("Install Ledger").press("Enter");
  await page.getByRole("link", { name: "App details" }).click();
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
    members: "workspace",
    access: "apps?app=github&view=access",
    runs: "apps?app=ledger&view=runs",
    deploy: "apps?app=ledger&view=deployments",
    github: "apps?app=github",
  })) {
    await page.goto(url.origin + "/" + path);
    await page.waitForLoadState("networkidle");
    await capture(n);
    if (n === "apps") {
      if ((await page.locator("#app-list li").count()) !== 1 || !(await button("Details for ledger").isVisible()))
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

workspace("Configure a desktop agent", async ({ page, url, button, capture, install, api }) => {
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
  const permissions = ["Read conversations", "Post and edit messages", "Add reactions"]
    .map(name => page.getByRole("checkbox", { name, exact: true }));
  async function checkPermissions(...expected) {
    for (const permission of permissions) await permission.waitFor();
    assert.deepEqual(await Promise.all(permissions.map(box => box.isChecked())), expected);
  }
  await checkPermissions(true, false, false);
  assert.equal(new URL(page.url()).searchParams.get("purpose"), "slack");
  await page.reload();
  await checkPermissions(true, false, false);
  await button("Tools").click();
  await tool.selectOption("post_message");
  await button("Connect account").click();
  await checkPermissions(false, true, false);
  assert.equal(new URL(page.url()).searchParams.get("purpose"), "publishing");
  await page.getByRole("heading", { name: "Shared Slack connection", exact: true }).waitFor();
  const scopes = page.locator("#custom-oauth-details");
  await scopes.filter({hasText: /requests chat:write from slack.com/}).waitFor();
  await permissions[0].check();
  await checkPermissions(true, true, false);
  await scopes.filter({hasText: /channels:history/}).waitFor();
  assert.match(await scopes.innerText(), /chat:write/);
  assert.doesNotMatch(await scopes.innerText(), /reactions:write/);
  assert.equal(await page.locator("#custom-oauth-target, #custom-oauth-client").count(), 0);
  await button("Copy callback URL").waitFor();
  console.log("PASS Public GitHub without a credential, private input survives setup, Slack setup follows the selected tool.");
  await page.goto(url.origin + "/connection");
  await button("Connect Claude").click();
  await page.getByRole("heading", { name: "Connect Claude", exact: true }).waitFor();
  await page.getByText("Temporary connection", { exact: true }).press("Enter");
  await page.getByRole("dialog", { name: "Connect Claude", exact: true })
    .getByText("Approved tools use the accounts linked to their apps.", { exact: false }).waitFor();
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
  await page.evaluate(() => {
    window.blockedCopy = navigator.clipboard.writeText;
    navigator.clipboard.writeText = () => new Promise(resolve => { window.completeCopy = resolve; });
  });
  await button("Copy client settings").click();
  await page.locator("summary").filter({ hasText: "Edit name" }).click();
  await page.getByRole("textbox", { name: "Server name" }).fill("Studio");
  await page.evaluate(() => {
    window.completeCopy();
    navigator.clipboard.writeText = window.blockedCopy;
  });
  assert.equal(await page.locator("#agent-client-result [role=status]").innerText(), "");
  const renamed = JSON.parse(await page.getByRole("textbox", { name: "Client settings", exact: true }).inputValue());
  assert.deepEqual(renamed.mcpServers, { "runtap-studio": settings.mcpServers.runtap });
  await button("Copy token").click();
  await page.getByText("Clipboard unavailable. Use Show token to copy it manually.").waitFor();
  assert(!(await page.locator("#agent-client-result textarea[aria-label=Token]").isVisible()));
  console.log("PASS manual settings fallback, token hidden");
  await button("Dismiss credentials").click();
  console.log("Dismiss focus", await page.evaluate(() => document.activeElement.innerText.slice(0, 55)));
  assert(await button("Connect Claude").evaluate((e) => e === document.activeElement));
  {
    await api("instance", { name: "Derive" }, "PUT");
    await page.reload();
    await page.getByText("Advanced setup", { exact: true }).press("Enter");
    await button("Scoped tokens").click();
    await button("Connect agent over stdio").click();
    await button("MCP JSON").waitFor();
    assert.equal(await button("MCP JSON").getAttribute("aria-pressed"), "true");
    await button("Claude").click();
    await page.getByText("Show settings", { exact: true }).press("Enter");
    const field = page.getByRole("textbox", { name: "Client settings", exact: true });
    assert.deepEqual(JSON.parse(await field.inputValue()), { mcpServers: { "runtap-derive": settings.mcpServers.runtap } });
    await button("Codex").click();
    assert.match(await field.inputValue(), /^\[mcp_servers\.runtap-derive\]\n/);
    assert.match(await field.inputValue(), /"--token-env","RUNTAP_DERIVE_MCP_STDIO_TOKEN"/);
    await button("Claude Code").click();
    const server = JSON.parse(await field.inputValue()).mcpServers["runtap-derive"];
    assert.deepEqual(server.env, { RUNTAP_DERIVE_MCP_STDIO_TOKEN: "${RUNTAP_DERIVE_MCP_STDIO_TOKEN}" });
    assert.deepEqual(server.args.slice(-2), ["--token-env", "RUNTAP_DERIVE_MCP_STDIO_TOKEN"]);
    console.log("PASS direct setup, focus and generic format");
  }
});

workspace("Configure an HTTP agent", async ({ page, url, button, capture, api }) => {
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
  await api("instance", { name: "Runtap – Acme Labs!" }, "PUT");
  await page.goto(url.origin + "/connection");
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
  await button("Scoped tokens").click();
  await button("Connect agent over HTTP").click();
  await button("MCP JSON").waitFor();
  assert.equal(await button("Claude").count(), 0);
  assert.equal(await page.locator(".formats img").count(), 3);
  await page.getByText("Show settings", { exact: true }).press("Enter");
  const field = page.getByRole("textbox", { name: "Client settings", exact: true });
  for (const name of ["Codex", "Claude Code", "MCP JSON"]) {
    await button(name).press("Enter");
    assert.equal(await button(name).getAttribute("aria-pressed"), "true");
    const config = await field.inputValue();
    if (name === "Codex") {
      assert.equal(config, `[mcp_servers.runtap-acme-labs]\nurl = "${url.origin}/mcp"\nbearer_token_env_var = "RUNTAP_ACME_LABS_MCP_HTTP_TOKEN"`);
    } else if (name === "Claude Code") {
      assert.deepEqual(JSON.parse(config).mcpServers["runtap-acme-labs"], {
        type: "http", url: url.origin + "/mcp", headers: { Authorization: "Bearer ${RUNTAP_ACME_LABS_MCP_HTTP_TOKEN}" },
      });
    } else {
      assert.deepEqual(JSON.parse(config), { url: url.origin + "/mcp", headers: { Authorization: "Bearer <scoped token>" } });
    }
    await button(name)
      .locator("img")
      .evaluate((e) => e.decode());
    assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }
  console.log("PASS 320px HTTP setting formats, labels, keyboard and logo decoding");
});
