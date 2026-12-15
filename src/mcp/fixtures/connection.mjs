import { verifyWorkspaceOAuth } from "./workspace-oauth.mjs";
import { maintainApp } from "./workspace.mjs";
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const sdk = resolve(process.env.RUNTAP_MCP_SDK_ROOT ?? "tests/journeys/mcp/node_modules/@modelcontextprotocol/sdk/dist/esm");
const [{ Client }, { StdioClientTransport }, { StreamableHTTPClientTransport }, { chromium }] = await Promise.all([
  import(pathToFileURL(join(sdk, "client/index.js"))),
  import(pathToFileURL(join(sdk, "client/stdio.js"))),
  import(pathToFileURL(join(sdk, "client/streamableHttp.js"))),
  import(pathToFileURL(process.env.RUNTAP_MCP_BROWSER_MODULE)),
]);

const binary = resolve(process.argv[2] ?? "target/release/runtap");
const directory = await mkdtemp("/tmp/rt-mcp-ui.");
const profile = join(directory, "daily profile");
const vault = join(directory, "vault");
await writeFile(vault, randomBytes(32).toString("hex"), { mode: 0o600 });
const daemon = spawn(binary, ["--profile", profile, "serve"], {
  stdio: ["ignore", "pipe", "inherit"], env: { ...process.env, RUNTAP_VAULT_KEY_FILE: vault },
});
const clients = [];
const evidence = process.env.RUNTAP_MCP_BROWSER_EVIDENCE;
let browser;

try {
  const pairing = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Local pairing unavailable")), 15000);
    daemon.once("error", reject);
    createInterface({ input: daemon.stdout }).on("line", line => {
      if (!line.startsWith("Pair ")) return;
      clearTimeout(timer);
      resolve(new URL(line.slice(5)));
    });
  });
  const origin = pairing.origin;
  const started = performance.now();
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_MCP_BROWSER_EXECUTABLE });
  const context = await browser.newContext({ viewport: { width: 430, height: 900 } });
  await context.grantPermissions(["clipboard-read", "clipboard-write"], { origin });
  const page = await context.newPage();
  page.setDefaultTimeout(10000);
  await page.goto(pairing.href);
  await page.getByRole("link", { name: "Connect an agent", exact: true }).waitFor();
  await page.getByRole("link", { name: "Approvals", exact: true }).press("Enter");
  await page.getByRole("heading", { name: "Approvals", exact: true }).waitFor();
  await page.getByText("No tool approvals.", { exact: true }).waitFor();
  await page.getByRole("button", { name: "Toggle navigation" }).click();
  await page.getByRole("link", { name: "Connections", exact: true }).click();
  const tokens = page.getByRole("button", { name: "Scoped tokens" });
  await page.getByText("Advanced setup", { exact: true }).press("Enter");
  await tokens.click();
  const empty = page.locator("#token-setup").getByText("Install tools from the catalog or add a remote connector in Integrations to give a client access to its tools.", { exact: true });
  await empty.waitFor();
  assert.equal(await empty.getByRole("link", { name: "catalog" }).getAttribute("href"), "/catalog");
  assert.equal(await empty.getByRole("link", { name: "Integrations" }).getAttribute("href"), "/accounts");
  assert.equal(await page.getByRole("button", { name: "Create scoped HTTP token", exact: true }).count(), 0);
  if (evidence) {
    await mkdir(evidence, { recursive: true });
    await page.screenshot({path: join(evidence, "empty.png"), fullPage: true});
  }
  await verifyWorkspaceOAuth({ page, origin, Client, StreamableHTTPClientTransport, evidence });
  await page.getByText("Advanced setup", {exact:true}).click();
  await tokens.click();
  assert.match(await page.locator("#token-setup").innerText(), /apps, integrations and personal schedules\. Approved tools use the accounts linked to their apps\./);
  const issued = page.waitForResponse(response => response.url().endsWith("/api/mcp/http-tokens") && response.request().method() === "POST");
  await page.getByRole("button", { name: "Connect agent over HTTP" }).press("Enter");
  const { token, id: grantId } = await (await issued).json();
  const workspace = new Client({ name: "empty-workspace", version: "1" });
  clients.push(workspace);
  await workspace.connect(new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
    requestInit: { headers: { authorization: "Bearer " + token } },
  }));
  const names = (await workspace.listTools()).tools.map(tool => tool.name);
  assert.ok(names.includes("runtap_search"));
  assert.ok(names.includes("__runtap.execute"));
  assert.ok(names.includes("__runtap.resume"));
  assert.ok(!names.includes("__runtap.schedule"));
  const discover = async query => (await workspace.callTool({ name: "runtap_search", arguments: { query } })).structuredContent;
  const catalog = async query => (await discover(query)).integrations;
  const overview = await catalog();
  assert.ok(overview.length && overview.every(entry => entry.description && !entry.tools && !entry.configuration));
  assert.ok((await catalog("ledger")).some(entry => entry.id === "ledger"));
  if (process.env.RUNTAP_CATALOG_DIR) {
    assert.ok((await catalog("public repository")).some(entry => entry.id === "github"));
    const github = (await catalog("find pull requests")).find(entry => entry.id === "github");
    assert.deepEqual(github.tools, ["list_pull_requests"]);
    assert.ok(!(await catalog("github releases jobs")).some(entry => entry.id === "github"));
    const mail = await catalog("send email");
    assert.deepEqual(mail.find(entry => entry.id === "gmail").tools, ["send_draft"]);
    assert.deepEqual(mail.find(entry => entry.id === "microsoft-365").tools, ["send_message"]);

    const search = await context.newPage();
    await search.goto(origin + "/catalog");
    await search.getByRole("button", {name:"Install GitHub", exact:true}).waitFor();
    const entries = await (await search.request.get(origin + "/api/catalog?feed=local")).json();
    const title = id => entries.find(entry => entry.id === id).title;
    const fetches = [];
    search.on("request", req => {
      if (new URL(req.url()).pathname === "/api/catalog") fetches.push(req.url());
    });
    for (const [query, expected, tool, suggestion] of [
      ["Find pull requests", ["github"], "list_pull_requests"],
      ["GitHub review pull requests", ["github"], "list_pull_requests"],
      ["GitHub search issues", ["github"], "search_issues"],
      ["GitHub stars and open issues", ["github"], "get_public_repository"],
      ["GitHub public repository stars and open issues", ["github"], "get_public_repository"],
      ["GitHub stars and open issues, review pull requests", ["github"], null],
      ["GITHUB.GET_REPOSITORY", ["github"], "get_repository"],
      ["Find GITHUB.GET_REPOSITORY", ["github"], "get_repository"],
      ["get_repository", ["github"], "get_repository"],
      ["google-calendar.free_busy", ["google-calendar"], "free_busy"],
      ["find send-email", ["gmail", "microsoft-365"]],
      ["search Gmail email", ["gmail"], "search_messages"],
      ["send email Gmail", ["gmail"], "send_draft"],
      ["Gmail send email draft", ["gmail"], "send_draft"],
      ["send email Microsoft 365", ["microsoft-365"], "send_message"],
      ["Gmail replace an email draft", [], undefined, "gmail"],
      ["post_message", ["discord", "slack"]],
      ["googlecalendar", ["google-calendar"]],
      ["google-drive export files", ["google-drive"]],
      ["notion search page", ["notion"]],
      ["insert a row", ["postgresql"], "insert_row"],
      ["Team chat", ["discord", "slack", "telegram"], null],
      ["Developer tools", ["github", "gitlab", "sentry"], null],
      ["spreadsheets", ["google-sheets"], null],
      ["Files", ["google-drive"], null],
      ["Calendars", ["google-calendar"], null],
      ["Email", ["gmail", "microsoft-365"], null],
      ["send a Slack message", [], undefined, "slack"],
      ["update Slack channel", [], undefined, "slack"],
      ["read Slack channels", [], undefined, "slack"],
      ["read Slack", [], undefined, "slack"],
      ["update Airtable table", [], undefined, "airtable"],
      ["create Airtable table", [], undefined, "airtable"],
      ["schedule Zoom meetings", [], undefined, "zoom"],
      ["post a message to Slack", ["slack"], "post_message"],
      ["post the message to Slack", ["slack"], "post_message"],
      ["update an Airtable record", ["airtable"], "update_record"],
      ["Slack update message", ["slack"], "update_message"],
      ["Airtable update record", ["airtable"], "update_record"],
      ["Zoom list meetings", ["zoom"], "list_meetings"],
      ["find a file in Google Drive", [], undefined, "google-drive"],
      ["delete a Slack workspace", [], undefined, "slack"],
      ["send to Slack and GitHub", []],
      ["slack.delete_messages", []],
      ["hetzner changes", [], undefined, "hetzner"],
      ["github.get_repo", []],
      ["github releases jobs", [], undefined, "github"],
      ["github create pull request", [], undefined, "github"],
    ]) {
      const { stdout, stderr, status } = spawnSync(binary, ["--profile", profile, "app", "catalog", query], { encoding: "utf8" });
      assert.equal(status, 0, stderr);
      const cli = JSON.parse(stdout);
      assert.deepEqual(cli.map(app => app.id), expected, "CLI: " + query);
      assert.equal(stderr.trim(), suggestion ? `No action matched. Search this catalog for '${suggestion}' to see its tools.` : "");
      const response = await discover(query);
      const { integrations } = response;
      assert.deepEqual(integrations.map(app => app.id), expected, "MCP: " + query);
      assert.deepEqual(response.suggestion, suggestion && { id: suggestion, title: title(suggestion) });
      if (suggestion) {
        assert.deepEqual(response.granted, []);
        assert.deepEqual(response.needs_review, []);
        assert.deepEqual(response.matches, {});
        assert.match(response.next, /runtap_search.*suggestion\.id/);
      }
      for (const row of integrations.filter(row => row.category)) {
        assert.deepEqual(row.tools, []);
        assert.equal(row.request, undefined);
        assert.equal(row.without_account, undefined);
        const listing = cli.find(app => app.id === row.id);
        assert.equal(listing.category, row.category);
        assert.equal(listing.capabilities, undefined);
        assert.equal(listing.without_account, undefined);
      }
      await search.getByLabel("Search catalog").fill(query);
      const headings = expected.length ? expected.map(title) : [suggestion ? "Explore " + title(suggestion) + " actions" : "No apps found"];
      assert.deepEqual(await search.locator("#catalog-list h2").allTextContents(), headings, "Dashboard: " + query);
      assert.equal(await search.locator(".catalog-item").count(), expected.length);
      assert.equal(await search.getByRole("button", {name:/^Install /}).count(), expected.length);
      if (tool) {
        assert.deepEqual(integrations[0].tools, [tool], "MCP tool: " + query);
        await search.getByText(tool, {exact:true}).waitFor();
      }
      if (tool === null) {
        assert.deepEqual(integrations[0].tools, [], "MCP tool: " + query);
        assert.deepEqual(await search.locator("#catalog-list [data-slot=badge]").allTextContents(), []);
      }
      if (tool === "get_public_repository") {
        assert.deepEqual(cli[0].without_account, [tool]);
        assert.deepEqual(integrations[0].without_account, [tool]);
      }
    }
    assert.deepEqual(fetches, []);
    await search.close();
    console.log("PASS offline catalog typing, CLI and MCP agree on qualified, ambiguous, multi-word and impossible requests.");
  }
  await assert.rejects(workspace.callTool({ name: "ledger.list" }), /outside the agent grant/);
  const call = async (name, args) => (await workspace.callTool({ name, arguments: args })).structuredContent;
  const inspect = tool => call("runtap_read", {topic: "app", app: "ledger", tool});
  const summary = await inspect();
  assert.deepEqual(Object.keys(summary.capabilities).sort(), [...summary.tools].sort());
  assert.equal(summary.capabilities.list.readOnly, true);
  assert.ok(summary.capabilities.record.description);
  assert.ok(Object.values(summary.capabilities).every(info =>
    Object.keys(info).every(key => ["description", "readOnly", "approval", "approvalPolicy"].includes(key))));
  if (process.env.RUNTAP_CATALOG_DIR) {
    const { capabilities } = await call("runtap_read", { topic: "app", app: "github" });
    assert.equal(capabilities.get_public_repository.readOnly, true);
    assert.equal(capabilities.create_issue.approval, true);
  }
  assert.deepEqual(await inspect("ledger.record"), await inspect("record"));
  await assert.rejects(inspect("other.record"), /Tool not found.*Omit tool/);
  await assert.rejects(call("runtap_query", {tool: "ledger.list"}), /outside the agent grant.*runtap_search/);
  await assert.rejects(call("runtap_request", {action: "workflow", app: "ledger", tools: ["list"]}), /plan.steps/);
  await assert.rejects(call("runtap_request", {action: "workflow", app: "ledger", plan: {}}), /run_as/);
  await assert.rejects(call("runtap_request", {action: "deploy", app: "demo"}), /files including app.ts/);
  if (process.env.RUNTAP_CATALOG_DIR) {
    const lookup = {topic:"app", app:"posthog", tool:"get_feature_flag"};
    const {configuration} = await call("runtap_read", lookup);
    assert.ok(configuration.choices.includes("https://eu.posthog.com"));
    const inspected = await call("runtap_read", {...lookup, origin:"https://eu.posthog.com"});
    assert.equal(inspected.tool.name, lookup.tool);
    await assert.rejects(call("runtap_read", {...lookup, origin:"https://unrelated.example"}));
  }
  const install = () => call("runtap_request", { action: "install", app: "journal", entry: "ledger", tools: ["list"] });
  const denied = await install();
  const url = id => origin + "/api/mcp/requests/" + id;
  const decide = (id, approve) => page.request.post(url(id), { headers: { origin }, data: { approve } });
  if (process.env.RUNTAP_CATALOG_DIR) {
    const ambiguous = await call("runtap_search", {query:"led.list"});
    assert.match(ambiguous.next,/No exact app ID/);
    const search = await call("runtap_search", {query:"github.get_repository"});
    assert.match(search.next,/Before calling it, use runtap_request/);
    const hinted = search.integrations.find(app => app.id === "github");
    assert.deepEqual(hinted.without_account, ["get_public_repository"]);
    const lookup = await call("runtap_read", {topic:"app",app:"github",tool:"get_repository"});
    assert.equal(lookup.account,"connect");
    assert.deepEqual(lookup.without_account, ["get_public_repository"]);
    assert.equal(lookup.alternative.name, "get_public_repository");
    const publicTool = await call("runtap_read", {topic:"app",app:"github",tool:hinted.without_account[0]});
    assert.equal(publicTool.account, "no_account");
    assert.equal(publicTool.requested_permissions, undefined);
    assert.equal(publicTool.tool.name, lookup.alternative.name);
    const posting = await call("runtap_read", {topic:"app",app:"slack",tool:"post_message"});
    assert.equal(posting.tool.approval, true);
    assert.deepEqual(posting.requested_permissions, {
      publishing: { access: "shared", purpose: "Post and edit messages", scopes: ["chat:write"] },
    });
    const mail = await call("runtap_read", {topic:"app",app:"gmail",tool:"search_messages"});
    assert.deepEqual(mail.requested_permissions, {
      google: { access: "personal", purpose: "Read mail", scopes: ["https://www.googleapis.com/auth/gmail.readonly", "openid"] },
    });
    const setup = await call("runtap_request", {action:"access",app:"github",tools:lookup.without_account});
    assert.equal(setup.status, "pending");
    const review = (await (await page.request.get(url(setup.request_id))).json()).review;
    assert.equal(review.action,"install");
    assert.deepEqual(review.tools, ["get_public_repository"]);
    assert.deepEqual(await (await page.request.get(origin + "/api/apps")).json(), []);
    assert.equal((await (await decide(setup.request_id,false)).json()).status,"denied");
  }
  assert.equal(denied.status, "pending");
  assert.equal((await (await decide(denied.request_id, false)).json()).status, "denied");
  assert.deepEqual(await (await page.request.get(origin + "/api/apps")).json(), []);
  assert.equal((await decide(denied.request_id, true)).status(), 409);
  const proposed = await install();
  await page.goto(origin + "/apps");
  await page.getByRole("link", { name: "Approvals, 1 pending", exact: true }).click();
  await page.getByRole("link", { name: /Install journal/ }).click();
  await page.getByRole("button", { name: "Approve request" }).waitFor();
  assert.equal(page.url(), proposed.approval_url);
  const scope = page.getByRole("heading", { name: "Agent access", exact: true }).locator("..");
  assert.deepEqual(await scope.locator("code").allInnerTexts(), ["journal.list"]);
  assert.match(await scope.innerText(), /Read only/);
  const preview = await (await page.request.get(url(proposed.request_id))).json();
  assert.equal(preview.review.app, "journal");
  assert.deepEqual(preview.review.tools, ["list"]);
  const approval = page.waitForResponse(response => response.url() === url(proposed.request_id) && response.request().method() === "POST");
  await page.getByRole("button", { name: "Approve request" }).press("Enter");
  const accepted = await (await approval).json();
  assert.equal(accepted.status, "approved", accepted.error);
  const reused = await call("runtap_request", {action:"access",app:"journal",tools:["list"]});
  assert.equal(reused.tool.name,"list");
  assert.equal(reused.account,"no_account");
  assert.equal(reused.already_granted, true);
  assert.equal(reused.status,"approved");
  assert.equal(reused.approval_url, undefined);
  const user = await (await page.request.get(origin + "/api/session")).json();
  assert.deepEqual(await (await page.request.get(origin + "/api/mcp/pending")).json(), { subject:user.subject, tools: 0, requests: [], jobs: [] });
  await page.getByRole("link", { name: "Approvals", exact: true }).waitFor();
  assert.equal((await decide(proposed.request_id, true)).status(), 409);
  assert.equal((await call("runtap_status", { request_id: proposed.request_id })).status, "approved");
  assert.deepEqual(await call("runtap_call", { tool: "journal.list" }), { notes: [] });
  const program = await call("__runtap.execute", {
    tools: ["journal.list"],
    code: 'return (await tools.call("journal.list", {})).notes.length;',
  });
  assert.equal(program.result, 0);
  await assert.rejects(call("__runtap.execute", {
    tools: ["journal.list", "journal.record"], code: "return true;",
  }), /outside the agent grant/);
  await assert.rejects(call("runtap_call", { tool: "journal.record", input: { message: "no" } }), /outside the agent grant/);
  console.log("PASS denied install left zero apps. Approved installation granted only the reviewed tool on the original connection.");
  let secondGrant;
  async function connect() {
    const response = await page.request.post(origin + "/api/mcp/http-tokens", { headers:{origin}, data:{workspace:true,tools:[]} });
    const issued = await response.json();
    secondGrant = issued.id;
    const client = new Client({name:"maintainer",version:"1"});
    clients.push(client);
    await client.connect(new StreamableHTTPClientTransport(new URL(origin+"/mcp"), {
      requestInit:{headers:{authorization:"Bearer "+issued.token}},
    }));
    return async (name,args) => (await client.callTool({name,arguments:args})).structuredContent;
  }
  for (const query of ["record", "cord", "find record"]) {
    const { installed, matches, integrations } = await call("runtap_search", { query });
    assert.ok(installed.includes("journal"));
    assert.deepEqual(matches.journal, ["record"]);
    assert.deepEqual(integrations.find(entry => entry.id === "ledger").tools, ["record"]);
  }
  assert.deepEqual((await catalog("ledger.list")).find(entry => entry.id === "ledger").tools, ["list"]);
  const lookup = await call("runtap_search", {query:"journal.list"});
  assert.deepEqual(lookup.matches.journal, ["list"]);
  assert.equal((await call("runtap_search", {query:"journal.list", after:"a"})).tool, undefined);
  assert.deepEqual(lookup.tool, (await call("runtap_read", {topic:"app", app:"journal", tool:"list"})).tool);
  assert.match(lookup.next, /runtap_query.*journal.list/);
  assert.deepEqual(await call("runtap_query", {tool:"journal." + lookup.tool.name}), {notes:[]});
  const exact = await call("runtap_search", {query:"JOURNAL.LIST"});
  assert.deepEqual(exact.tool, lookup.tool);
  assert.deepEqual(exact.granted, [{app:"journal", tool:"list"}]);
  const suggestion = await call("runtap_search", {query:"jour.list"});
  assert.deepEqual(suggestion.installed, ["journal"]);
  assert.match(suggestion.next, /No exact app ID/);
  assert.equal(suggestion.tool, undefined);
  assert.equal(suggestion.granted_tools, undefined);
  const write = await call("runtap_search", {query:"journal.record"});
  assert.deepEqual(write.granted, []);
  assert.ok(write.tool.input.required.includes("message"));
  assert.match(write.next, /runtap_request.*access.*journal.*record/);
  const broad = await call("runtap_search", {query:"journal"});
  assert.equal(broad.tool, undefined);
  assert.deepEqual(broad.granted_tools, [lookup.tool]);
  assert.match(broad.next, /runtap_query.*journal/);
  assert.equal((await call("runtap_search", {query:"journal", after:"a"})).granted_tools, undefined);
  assert.equal((await call("runtap_search", {})).granted_tools, undefined);
  assert.deepEqual(await catalog("ledger.cord"), []);
  assert.match((await call("runtap_search", {query:"journal.missing"})).next, /No matching tool.*runtap_read.*omitting tool/);
  const split = await call("runtap_search", {query:"find record list"});
  assert.ok(!split.integrations.some(entry => entry.id === "ledger"));
  assert.ok(!split.matches.journal?.length);
  await maintainApp({ call, connect, context, evidence, workspace });
  if (process.env.RUNTAP_CATALOG_DIR) {
    for (const [entry, tool, query, unsupported] of [
      ["airtable", "update_record", "update an Airtable record", "create Airtable table"],
      ["gmail", "send_draft", "Gmail send email draft", "Gmail replace an email draft"],
      ["slack", "post_message", "send a Slack message", "update Slack channel"],
      ["microsoft-365", "send_message", "send email Microsoft 365", "delete Microsoft 365 calendar"],
      ["github", "get_public_repository", "GitHub stars and open issues", "GitHub create pull request"],
    ]) {
      const request = await call("runtap_request", { action: "install", app: entry, entry, tools: [tool] });
      assert.equal((await (await decide(request.request_id, true)).json()).status, "approved");
      const result = await call("runtap_search", { query });
      assert.deepEqual(result.granted, [{ app: entry, tool }], query);
      assert.equal(result.tool.name, tool);
      if (entry === "gmail" || entry === "slack") {
        const phrases = entry === "gmail" ? ["send an email", "send the draft"]
          : ["post a message in a thread", "post a thread reply", "send a Slack message to a conversation"];
        for (const phrase of phrases) {
          const found = await call("runtap_search", { query: phrase });
          assert.deepEqual(found.granted, [{ app: entry, tool }], phrase);
          assert.deepEqual(found.matches[entry], [tool], phrase);
        }
        const scoped = await call("__runtap.execute", {
          tools: [entry + "." + tool],
          code: `const hits = [];
            for (const q of ${JSON.stringify([...phrases, unsupported])}) {
              hits.push((await tools.search(q)).map(tool => tool.name));
            }
            return hits;`,
        });
        assert.deepEqual(scoped.result, [...phrases.map(() => [entry + "." + tool]), []]);
      }
      const unknown = await call("runtap_search", { query: unsupported });
      assert.equal(unknown.suggestion.id, entry);
      assert.deepEqual(unknown.matches, {});
      assert.deepEqual(unknown.granted, []);
      assert.equal(unknown.tool, undefined);
    }
    console.log("PASS installed actions keep the exact granted tool. Unsupported tasks only suggest the service.");
  }
  assert.ok((await page.request.delete(origin + "/api/mcp/grants/" + secondGrant, { headers:{origin} })).ok());
  await page.getByRole("link", { name: "Connections", exact: true }).click();
  await page.getByRole("link", { name: "Integrations", exact: true }).click();
  await page.getByRole("list", { name: "App access" }).getByRole("listitem")
    .filter({ hasText: "journal" }).getByRole("link", { name: /Unlinked HTTP token/ }).click();
  await page.waitForFunction(id => document.activeElement?.id === "grant-" + id, grantId);
  const grant = page.getByRole("listitem").filter({ hasText: grantId.slice(0,12) });
  const automation = await grant.getByRole("link", { name: "View automations" }).getAttribute("href");
  assert.equal(automation, "/automations?connection=" + grantId);
  await page.getByText("Apps and approved automations continue independently.", {exact:false}).waitFor();
  await grant.getByRole("button", { name: "Revoke access" }).click();
  await grant.waitFor({ state: "detached" });
  assert.equal((await page.request.post(origin + "/mcp", { headers: { authorization: "Bearer " + token } })).status(), 401);
  const remaining = page.getByRole("status").getByRole("link", { name: "View automations" });
  assert.equal(await remaining.getAttribute("href"), automation);
  await remaining.click();
  const created = page.getByRole("link").filter({hasText:"Monday team check-in"});
  await created.getByText("Version changed").waitFor();
  await created.getByText("Paused", {exact:true}).waitFor();
  await page.getByRole("link", {name:"Show all automations"}).click();
  await page.waitForURL(origin + "/automations");
  await created.waitFor();
  assert.equal(new URL(page.url()).search, "");
  console.log("PASS empty workspace discovered the catalog and started with no app access. Revocation ended access.");
  console.log("PASS the owner could identify the disconnected agent’s paused, superseded work without restoring its grant.");
  for (const id of ["ledger", "ledger-2"]) {
    await page.goto(origin + "/catalog");
    const builtIn = page.getByRole("button", { name: "Sample apps", exact: true });
    const install = page.getByRole("button", { name: "Install Ledger", exact: true });
    await builtIn.or(install).first().waitFor();
    if (await builtIn.isVisible()) await builtIn.click();
    await install.click();
    await page.locator("#install-catalog").getByRole("button", { name: "Install Ledger", exact: true }).click();
    await page.waitForURL(url => url.pathname === "/apps" && url.searchParams.get("app") === id);
  }
  await page.route(origin + "/api/apps/ledger-2/manifest", route => route.fulfill({ status: 503 }), { times: 1 });
  await page.goto(origin + "/connection?app=ledger-2");
  const connection = page.locator("form").filter({ has: page.getByRole("heading", { name: "Connect with a scoped token" }) });
  await connection.getByRole("button", { name: "Retry loading tools", exact: true }).waitFor();
  await page.route(origin + "/api/apps/ledger-2/manifest", async route => {
    const response = await route.fetch();
    const manifest = await response.json();
    manifest.tools.push({name: "conditional", approval: true, approvalPolicy: "input"});
    await route.fulfill({ response, json: manifest });
  }, { times: 1 });
  await connection.getByRole("button", { name: "Retry loading tools", exact: true }).click();
  const picker = connection.getByLabel("Add a tool");
  await picker.locator('option[value="list"]').waitFor({ state: "attached" });
  assert.equal(await connection.getByRole("combobox", { name: "App", exact: true }).inputValue(), "ledger-2");
  assert.equal(await picker.locator('option[value="conditional"]').textContent(), "conditional · May need approval");
  await picker.press("l");
  assert.equal(await connection.getByLabel("Allowed tools (app.tool, separated by commas)", { exact: true }).inputValue(), "ledger-2.list");
  assert.equal(await picker.locator('option[value="list"]').count(), 0, "A selected tool cannot be added twice");

  async function copyCredentials(button, transport, dismiss = true) {
    await connection.getByRole("button", { name: button, exact: true }).click();
    const settings = connection.getByRole("region", { name: "MCP client settings" });
    const heading = settings.getByRole("heading", { name: transport, exact: true });
    await heading.waitFor();
    assert.equal(await heading.evaluate(node => document.activeElement === node), true);
    await settings.getByText("ledger-2.list", { exact: true }).waitFor();
    assert.ok(await connection.getByLabel("Allowed tools (app.tool, separated by commas)", { exact: true }).isDisabled());
    for (const label of ["Show settings", "Show token"]) {
      const disclosure = settings.locator("details").filter({ has: page.getByText(label, { exact: true }) });
      assert.equal(await disclosure.getAttribute("open"), null);
    }
    await settings.getByRole("button", { name: "Copy client settings", exact: true }).click();
    await settings.getByText("Client settings copied.", { exact: true }).waitFor();
    const json = await page.evaluate(() => navigator.clipboard.readText());
    await settings.getByRole("button", { name: "Copy token", exact: true }).click();
    await settings.getByText("Token copied.", { exact: true }).waitFor();
    const token = await page.evaluate(() => navigator.clipboard.readText());
    assert.match(token, /^[a-f0-9]{64}$/);
    assert.ok(!json.includes(token), "Settings copy must omit the secret");
    assert.equal(await settings.locator("details[open]").count(), 0, "Copy must not reveal settings or tokens");
    if (evidence) {
      await mkdir(evidence, { recursive: true });
      await settings.screenshot({path: join(evidence, transport === "Local stdio settings" ? "stdio.png" : "http.png")});
    }
    const generic = JSON.parse(json);
    for (const format of ["Codex", "Claude Code"]) {
      await settings.getByRole("button", { name: format, exact: true }).click();
      await settings.getByRole("button", { name: "Copy client settings", exact: true }).click();
      await settings.getByText("Client settings copied.", { exact: true }).waitFor();
      const config = await page.evaluate(() => navigator.clipboard.readText());
      assert.ok(!config.includes(token), "Client configuration must never include a token");
      if (format === "Codex") {
        const expected = generic.url
          ? [`url = ${JSON.stringify(generic.url)}`, 'bearer_token_env_var = "RUNTAP_MCP_HTTP_TOKEN"']
          : [`command = ${JSON.stringify(generic.command)}`, `args = ${JSON.stringify(generic.args)}`, 'env_vars = ["RUNTAP_MCP_STDIO_TOKEN"]'];
        assert.equal(config, ["[mcp_servers.runtap]", ...expected].join("\n"));
      } else {
        const entry = generic.url
          ? { type: "http", url: generic.url, headers: { Authorization: "Bearer ${RUNTAP_MCP_HTTP_TOKEN}" } }
          : { type: "stdio", ...generic, env: { RUNTAP_MCP_STDIO_TOKEN: "${RUNTAP_MCP_STDIO_TOKEN}" } };
        assert.deepEqual(JSON.parse(config), { mcpServers: { runtap: entry } });
      }
      const edit = settings.locator("summary").filter({ hasText: "Edit name" });
      const server = settings.getByRole("textbox", { name: "Server name" });
      assert.equal(await server.isVisible(), false);
      await edit.press("Enter");
      await server.fill("東京");
      assert.equal(await settings.getByRole("alert").count(), 1);
      assert.equal(await settings.getByRole("button", { name: "Copy client settings", exact: true }).count(), 0);
      await server.fill("Ops Team");
      assert.equal(await settings.getByRole("status").innerText(), "");
      await settings.getByRole("button", { name: "Copy client settings", exact: true }).click();
      await settings.getByText("Client settings copied.", { exact: true }).waitFor();
      const named = await page.evaluate(() => navigator.clipboard.readText());
      assert.ok(!named.includes(token) && !named.includes("RUNTAP_MCP_"));
      const variable = "RUNTAP_OPS_TEAM_MCP_" + (generic.url ? "HTTP" : "STDIO") + "_TOKEN";
      if (format === "Codex") {
        const args = generic.args && [...generic.args, "--token-env", variable];
        const values = generic.url
          ? [`url = ${JSON.stringify(generic.url)}`, `bearer_token_env_var = "${variable}"`]
          : [`command = ${JSON.stringify(generic.command)}`, `args = ${JSON.stringify(args)}`, `env_vars = ["${variable}"]`];
        assert.equal(named, ["[mcp_servers.runtap-ops-team]", ...values].join("\n"));
        if (args) await readLedger(new StdioClientTransport({command: generic.command, args, env: {[variable]:token}}));
      } else {
        const placeholder = "${" + variable + "}";
        const entry = generic.url
          ? { type: "http", url: generic.url, headers: { Authorization: "Bearer " + placeholder } }
          : { type: "stdio", command: generic.command, args: [...generic.args, "--token-env", variable], env: { [variable]: placeholder } };
        assert.deepEqual(JSON.parse(named), { mcpServers: { "runtap-ops-team": entry } });
      }
      await server.clear();
      assert.equal(await settings.getByRole("status").innerText(), "");
      await edit.press("Enter");
      await settings.getByRole("button", { name: "Copy client settings", exact: true }).click();
      await settings.getByText("Client settings copied.", { exact: true }).waitFor();
      assert.equal(await page.evaluate(() => navigator.clipboard.readText()), config);
    }
    if (dismiss) {
      await connection.getByRole("button", { name: "Dismiss credentials", exact: true }).click();
      assert.equal(await settings.count(), 0);
      assert.ok(await connection.getByRole("button", { name: button, exact: true }).evaluate(node => document.activeElement === node));
    }
    return { settings: JSON.parse(json), token };
  }

  async function readLedger(transport) {
    const client = new Client({ name: "dashboard-connection-fixture", version: "1" });
    clients.push(client);
    await client.connect(transport);
    assert.equal(client.getServerVersion().name, "runtap");
    const names = (await client.listTools()).tools.map(tool => tool.name);
    assert.ok(names.includes("ledger-2.list"));
    assert.ok(!names.includes("runtap_search"));
    await assert.rejects(client.callTool({ name: "runtap_search", arguments: {} }), /outside the agent grant/);
    assert.ok(!names.includes("ledger.list"));
    assert.ok(!names.includes("ledger-2.record"));
    assert.deepEqual((await client.callTool({ name: "ledger-2.list" })).structuredContent, { notes: [] });
    await assert.rejects(client.callTool({ name: "ledger-2.record", arguments: { message: "ungranted" } }), /outside the agent grant/);
  }

  const stalled = Promise.withResolvers();
  await page.route(origin + "/api/mcp/grants", async route => {
    await stalled.promise;
    await route.continue();
  }, { times: 1 });
  const stdio = await copyCredentials("Create scoped stdio grant", "Local stdio settings");
  stalled.resolve();
  assert.equal(await realpath(stdio.settings.command), await realpath(binary));
  if (process.env.RUNTAP_EXPECT_MCP_LAUNCHER) {
    assert.equal(stdio.settings.command, process.env.RUNTAP_EXPECT_MCP_LAUNCHER);
  }
  assert.deepEqual(stdio.settings.args, ["--profile", await realpath(profile), "stdio"]);
  assert.deepEqual(stdio.settings.env, { RUNTAP_MCP_STDIO_TOKEN: "<scoped token>" });
  await readLedger(new StdioClientTransport({
    ...stdio.settings, env: { RUNTAP_MCP_STDIO_TOKEN: stdio.token },
  }));
  const stdioElapsedMs = Math.round(performance.now() - started);
  const http = await copyCredentials("Create scoped HTTP token", "Streamable HTTP settings", false);
  assert.equal(http.settings.url, origin + "/mcp");
  assert.deepEqual(http.settings.headers, { Authorization: "Bearer <scoped token>" });
  await readLedger(new StreamableHTTPClientTransport(new URL(http.settings.url), {
    requestInit: { headers: { authorization: "Bearer " + http.token } },
  }));
  const activeHttpGrant = page.locator("#agent-grants").getByRole("listitem").filter({ hasText: "Unlinked HTTP token" });
  await activeHttpGrant.getByRole("button", { name: "Revoke access", exact: true }).click();
  await connection.getByRole("region", { name: "MCP client settings" }).waitFor({ state: "detached" });
  const revoked = await page.request.post(http.settings.url, { headers: { authorization: "Bearer " + http.token } });
  assert.equal(revoked.status(), 401);
  const stale = await page.request.post(origin + "/api/mcp/stdio-grants", {
    headers: { origin }, data: { tools: [{ app: "ledger-2", tool: "missing" }] },
  });
  assert.equal(stale.status(), 403, "Stdio issuance rejects unpublished tools");
  console.log(JSON.stringify({ stdioElapsedMs, bothElapsedMs: Math.round(performance.now() - started),
    viewport: 430, transports: ["stdio", "streamable HTTP"], task: "ledger-2.list", outcome: "verified" }));
} finally {
  for (const client of clients.reverse()) await client.close().catch(() => {});
  await browser?.close();
  if (daemon.exitCode === null) {
    daemon.kill("SIGTERM");
    await once(daemon, "exit", { signal: AbortSignal.timeout(8000) });
  }
  await rm(directory, { recursive: true, force: true });
}
