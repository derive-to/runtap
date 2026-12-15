import assert from "node:assert/strict";
import { workspace } from "./workspace.mjs";
import { join } from "node:path";
import { createServer } from "node:http";
import { randomBytes } from "node:crypto";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { UnauthorizedError } from "@modelcontextprotocol/sdk/client/auth.js";
import { StreamableHTTPClientTransport as Http } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

const secret = () => randomBytes(32).toString("hex");

workspace("Review a shared destination", async ({ page, url, api, out, capture }) => {
  const { origin } = url;
  await page.goto(url.href);
  await page.getByText("Install Ledger", { exact: true }).waitFor();
  const shot = (label) => capture(label, { fullPage: true, mobileLast: true });
  const clients = [];
  const callback = createServer((_, response) =>
    response.writeHead(200, { "Cache-Control": "no-store" }).end("Return to client."),
  );
  await new Promise((r) => callback.listen(0, "127.0.0.1", r));
  const redirect = "http://127.0.0.1:" + callback.address().port + "/callback";
  try {
    const identity = {};
    const tokens = [];
    const service = "https://runtap-account-fixture.invalid";
    await page.goto(origin + "/accounts");
    await page.getByText("Connect with an access token", { exact: true }).click();
    for (const label of ["Personal", "Work", "Team"]) {
      const form = page.locator("#connect-account");
      await form.getByLabel("Account name").fill(label);
      await form.getByLabel("Provider HTTPS origin").fill(service);
      const token = secret();
      tokens.push(token);
      await form.getByLabel("Provider access token").fill(token);
      const done = page.waitForResponse((r) => r.url().endsWith("/api/accounts") && r.request().method() === "POST");
      await form.getByRole("button", { name: "Connect account", exact: true }).click();
      const response = await done;
      assert.equal(response.status(), 201);
      identity[label] = (await response.json()).id;
    }
    assert.equal(new Set(Object.values(identity)).size, 3);
    console.log("PASS three fixture identities connected via dashboard.");
    const rename = page.getByRole("button", { name: /^Rename Personal/ }).first();
    await rename.press("Enter");
    const dialog = page.getByRole("dialog");
    await dialog.waitFor();
    const cancel = dialog.getByRole("button", { name: "Cancel" });
    await dialog.getByLabel("New account name").fill("Cancelled name");
    await cancel.evaluate(async button => {
      const dialog = button.closest("dialog");
      button.click();
      if (dialog.open) throw new Error("Cancel left the account editor open");
      document.activeElement.click();
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error("Cancel did not close the account editor")), 7500);
        dialog.addEventListener("close", () => { clearTimeout(timer); resolve(); }, { once: true });
      });
    });
    assert.equal(await dialog.getByLabel("New account name").inputValue(), "Personal");
    await dialog.getByLabel("New account name").fill("Uncommitted name");
    await shot("dialog");
    await page.keyboard.press("Escape");
    await dialog.waitFor({ state: "hidden" });
    assert(await rename.evaluate((el) => document.activeElement === el));
    await rename.press("Enter");
    assert.equal(await dialog.getByLabel("New account name").inputValue(), "Personal");
    await cancel.click();
    await dialog.waitFor({ state: "hidden" });
    await page.setViewportSize({ width: 1366, height: 900 });
    console.log("PASS dialog cancel, Escape, return focus and abandon draft");
    const data = {};
    for (const [label, title] of Object.entries({
      Work: "Review release notes",
      Personal: "Book dentist",
      Team: "Publish weekly digest",
    }))
      data[identity[label]] = title;
    const files = {
      "app.ts": `import {defineApp} from '@runtap/sdk';
 const tasks=${JSON.stringify(data)};
 export default defineApp({
  name:'Agenda',
  accounts:{inbox:{origin:'${service}',scope:'personal',many:true},board:{origin:'${service}',scope:'app',many:true}},
  migrations:["CREATE TABLE sent(message TEXT,destination TEXT)"],
  tools:{send:{description:'Send a message to the selected board',approval:true,input:{type:'object',properties:{to:{type:'string'},subject:{type:'string'},message:{type:'string'}}},async run(ctx,input){
   const [chosen]=await ctx.accounts('board');
   await ctx.sql.execute('INSERT INTO sent VALUES (?,?)',[input.message,tasks[chosen.id]]);
   return {ok:true};
  }},history:{description:'List sent messages',readOnly:true,input:{type:'object',properties:{}},async run(ctx){return {rows:await ctx.sql.query('SELECT * FROM sent')}}}, today:{description:'List my tasks and team work for today',readOnly:true,input:{type:'object',properties:{}},async run(ctx){
   const list=async(slot)=>(await ctx.accounts(slot)).map(x=>tasks[x.id]).sort();
   return {mine:await list('inbox'),shared:await list('board')};
  }}}
 });`,
    };
    const app = "agenda";
    await api("apps", { id: app });
    const rev = await api(
      "apps/agenda/source",
      { files: [{ path: "app.ts", base64: Buffer.from(files["app.ts"]).toString("base64") }] },
      "PUT",
    );
    assert.equal((await api("apps/agenda/deploy", { revision: rev.revision })).runtime, "workerd");
    const access = origin + "/apps?app=agenda&view=access";
    const link = async (label) => {
      await page.getByLabel("Add a connected account").selectOption({ label });
      await page.getByRole("button", { name: "Link account", exact: true }).click();
      await page.getByRole("button", { name: "Unlink account " + label, exact: true }).waitFor();
    };
    await page.goto(access);
    const slot = page.getByLabel("Account purpose", { exact: true });
    await slot.selectOption({ label: "Inbox · Personal" });
    await link("Personal");
    await link("Work");
    await shot("personal");
    await slot.selectOption({ label: "Board · Shared" });
    await link("Team");
    await shot("team");
    const authorize = async (name, label) => {
      const { client_id } = await api("oauth/clients", {
        name,
        redirect_uri: redirect,
        tools: [
          { app, tool: "send" },
          { app, tool: "history" },
        ],
      });
      await page.goto(origin + "/connection");
      const row = page.locator("#mcp-client-list > li").filter({ hasText: name });
      await row.getByText("Personal accounts", { exact: true }).click();
      await row.getByLabel("Personal account access").selectOption("selected");
      const choice = row.getByRole("checkbox", { name: new RegExp("agenda.*" + label + ".*inbox") });
      await choice.check();
      const policy = origin + "/api/oauth/clients/" + client_id + "/accounts";
      const entered = page.waitForRequest((request) => request.url() === policy && request.method() === "PUT");
      const release = Promise.withResolvers();
      const panel = row.getByText("Personal accounts", { exact: true });
      const mode = row.getByLabel("Personal account access");
      const saved = row.getByText("Personal account access saved.");
      await page.route(policy, async (route) => {
        if (route.request().method() === "PUT") await release.promise;
        await route.continue();
      });
      try {
        await row.getByRole("button", { name: "Save account access" }).click();
        await entered;
        assert(await mode.isDisabled(), "Saving account access must lock the reviewed mode");
        assert(await choice.isDisabled(), "Saving account access must lock the reviewed identity");
        await panel.click();
        await panel.click();
        assert(await choice.isDisabled());
        assert(await choice.isChecked());
      } finally {
        release.resolve();
      }
      await saved.waitFor();
      await page.unroute(policy);
      await panel.click();
      const reload = page.waitForResponse((response) => response.url() === policy);
      await panel.click();
      const { policy: stored } = await (await reload).json();
      assert.deepEqual(stored, { mode: "selected", accounts: [{ app, account: identity[label] }] });
      await choice.waitFor();
      assert(await choice.isChecked());
      await row.getByRole("button", { name: "Save account access" }).click();
      await saved.waitFor();
      await choice.uncheck();
      assert(await saved.isHidden(), "Changing access clears the saved confirmation");
      await choice.check();
      let url, verifier, tokens;
      const state = secret();
      const authProvider = {
        redirectUrl: redirect,
        clientMetadata: { client_name: name, redirect_uris: [redirect], token_endpoint_auth_method: "none" },
        clientInformation: () => ({ client_id, issuer: origin }),
        state: () => state,
        saveCodeVerifier(v) {
          verifier = v;
        },
        codeVerifier: () => verifier,
        redirectToAuthorization(v) {
          url = v;
        },
        tokens: () => tokens,
        saveTokens(v) {
          tokens = v;
        },
      };
      const flow = new Http(new URL(origin + "/mcp"), { authProvider });
      const initial = new Client({ name, version: "1" });
      clients.push(initial);
      await assert.rejects(initial.connect(flow), UnauthorizedError);
      await page.goto(url.href);
      const allow = page.getByRole("button", { name: "Allow", exact: true });
      await allow.waitFor();
      const consent = await page.locator("body").innerText();
      assert.ok(consent.includes(label));
      await shot("consent-" + label);
      await allow.press("Enter");
      await page.waitForURL((u) => u.origin + u.pathname === redirect);
      const params = new URL(page.url()).searchParams;
      assert.equal(params.get("state"), state);
      await flow.finishAuth(params.get("code"));
      return async () => {
        const client = new Client({ name, version: "1" });
        clients.push(client);
        await client.connect(new Http(new URL(origin + "/mcp"), { authProvider }));
        return client;
      };
    };
    const laptop = await authorize("Laptop client", "Work");
    const client = await laptop();
    const invoke = async (tool, args = {}) => {
      const r = await client.callTool({ name: "agenda." + tool, arguments: args });
      assert(!r.isError, r.content?.[0]?.text);
      return r.structuredContent;
    };
    const input = { to: "Release team", subject: "Cargo review", message: "Cargo and Rust are ready for review." };
    const request = async () => {
      const r = await invoke("send", input);
      assert.equal(r.status, "approval_required");
      return r.approval_id;
    };
    const id = await request();
    assert.equal(await request(), id);
    const open = async (id) => {
      await page.goto(origin + "/connection?approval=" + id);
      const row = page.locator("#approval-" + id);
      await row.getByRole("button", { name: "Approve call" }).waitFor();
      return row;
    };
    const row = await open(id);
    const active = page.locator("#navigation [aria-current]");
    assert.equal(await active.locator('span:not([data-slot="badge"])').innerText(), "Approvals");
    assert.equal(await active.locator('[data-slot="badge"]').innerText(), "1");
    assert.equal(await active.getAttribute("aria-label"), "Approvals, 1 pending");
    assert.equal(await page.locator("#agent-approvals").getAttribute("data-slot"), "card");
    await shot("proposal");
    await page.setViewportSize({ width: 1366, height: 900 });
    await page.getByRole("button", { name: "Collapse sidebar" }).click();
    assert.equal(await active.locator('[data-slot="badge"]').innerText(), "1");
    assert.equal(await active.getAttribute("aria-label"), "Approvals, 1 pending");
    await page.screenshot({ path: join(out, "inbox-compact.png") });
    await page.getByRole("button", { name: "Expand sidebar" }).click();
    await page.setViewportSize({ width: 390, height: 900 });
    const change = async (id) => {
      const response = page.waitForResponse((r) => r.url().endsWith("/" + id + "/approve"));
      await page
        .locator("#approval-" + id)
        .getByRole("button", { name: "Approve call" })
        .press("Enter");
      return (await response).status();
    };
    const other = await page.context().newPage();
    await other.goto(access);
    await other.getByLabel("Account purpose", { exact: true }).selectOption({ label: "Board · Shared" });
    const unlink = other.getByRole("button", { name: "Unlink account Team", exact: true });
    await unlink.click();
    await unlink.waitFor({ state: "detached" });
    await other.getByLabel("Add a connected account").selectOption({ label: "Personal" });
    await other.getByRole("button", { name: "Link account", exact: true }).click();
    await other.getByRole("button", { name: "Unlink account Personal", exact: true }).waitFor();
    await other.close();
    const decision = await change(id);
    console.log("After shared identity switched, approval HTTP", decision);
    assert.equal(decision, 409);
    assert.deepEqual((await invoke("history")).rows, []);
    const proposed = await api("mcp/approvals/" + id, undefined, "GET");
    assert.deepEqual(proposed.destinations.accounts.map((x) => x.label).sort(), ["Team", "Work"]);
    assert(!JSON.stringify(proposed).includes("fingerprint"));
    assert(!tokens.some((t) => JSON.stringify(proposed).includes(t)));
    await page.route("**/api/mcp/approvals?*", route => route.fulfill({ status: 503 }), { times: 1 });
    await row.getByRole("button", { name: "Deny call" }).click();
    await page.getByText("Tool call denied.", { exact: true }).waitFor();
    await page.getByText(/Couldn’t load tool approvals/).waitFor();
    assert.equal(await row.getByRole("button").count(), 0);
    assert.deepEqual((await invoke("history")).rows, []);
    const next = await request();
    assert.notEqual(next, id);
    await page.getByRole("link", { name: "Approvals", exact: true }).click();
    const updated = page.locator("#approval-" + next);
    await updated.getByText("Edit input as JSON").click();
    const edited = { ...input, message: "Only Cargo needs review." };
    const text = updated.getByLabel("Input for agenda.send");
    await text.fill(JSON.stringify({ message: Array(160).fill("Long text") }, null, 2));
    const editor = await text.evaluate((e) => [e.clientHeight, e.scrollHeight]);
    console.log("Raw editor", editor);
    assert.ok(editor[0] < 230 && editor[1] > editor[0]);
    await text.fill("{");
    assert(await updated.getByRole("button", { name: "Approve call" }).isDisabled());
    await text.fill(JSON.stringify(input, null, 2));
    await updated.getByText("Edit input as JSON").click();
    const field = updated.getByLabel("message", { exact: true });
    await field.fill("Review this line\n".repeat(29) + "And this last line");
    console.log("Long message", await field.evaluate((el) => [el.scrollHeight, el.clientHeight]));
    assert.ok(await field.evaluate((el) => el.scrollHeight <= el.clientHeight + 1));
    await field.fill("Temporary");
    await updated.getByRole("button", { name: "Restore original input" }).click();
    assert.equal(await field.inputValue(), input.message);
    await field.fill(edited.message);
    assert.equal(await field.inputValue(), edited.message);
    assert.deepEqual(JSON.parse(await text.inputValue()), edited);
    await shot("edited");
    await page.route("**/api/mcp/approvals?*", route => route.fulfill({ status: 503 }));
    assert.equal(await change(next), 202);
    await page.getByText("Tool call approved.", { exact: true }).waitFor();
    const replay = await page.request.post(origin + "/api/mcp/approvals/" + next + "/approve", {
      headers: { Origin: origin },
      data: {},
    });
    assert.equal(replay.status(), 409);
    await page.waitForTimeout(500);
    assert.deepEqual((await invoke("history")).rows, [{ message: edited.message, destination: "Book dentist" }]);
    await updated.getByText("succeeded", { exact: true }).waitFor();
    await page.getByText(/Couldn’t load tool approvals/).waitFor();
    console.log(
      "PASS stale account 409, zero writes, reviewed labels only, edited content delivered to replacement fixture, replay 409, one write.",
    );
  } finally {
    for (const client of clients) await client.close().catch(() => {});
    callback.close();
  }
});
