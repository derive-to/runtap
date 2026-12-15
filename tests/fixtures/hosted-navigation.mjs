import assert from "node:assert/strict";
import { createHash, randomBytes } from "node:crypto";
import { mkdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { hosted } from "./hosted.mjs";
import { changedSignIn, leaveDuringLookup, loadingStates, sessionRecovery, stableNavigation, steadyChooser } from "./dashboard-stability.mjs";

const screens = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
if (screens) await mkdir(screens, { recursive: true });
await hosted(resolve(process.argv[2]), changedSignIn);
await hosted(resolve(process.argv[2]), async ({ member, operator, memberId, operatorId, origin }) => {
  await stableNavigation(operator, origin);
  await leaveDuringLookup(operator, memberId);
  await loadingStates(operator, origin);
  await sessionRecovery(operator, origin);
  await operator.goto(origin + "/workspace");
  await sharedRegistration(origin, operator, member, operatorId, memberId);
  await member.goto(origin + "/connection");
  await member.getByRole("link", { name: "Runtap", exact: true }).waitFor();
  await operator.goto(origin + "/workspace?view=general");
  const name = operator.getByLabel("Workspace name", { exact: true });
  await name.waitFor();
  assert.equal(await name.inputValue(), "Runtap");
  await operator.bringToFront();
  const rename = await operator.request.put(origin + "/api/instance", {
    headers: { Origin: origin }, data: { name: "Acme Labs" },
  });
  assert.equal(rename.status(), 204);
  await operator.evaluate(() => window.dispatchEvent(new Event("focus")));
  await operator.getByRole("link", { name: "Acme Labs", exact: true }).waitFor();
  assert.equal(await name.inputValue(), "Acme Labs");
  assert.ok(await operator.getByRole("button", { name: "Save changes" }).isDisabled());
  await member.bringToFront();
  await member.evaluate(() => window.dispatchEvent(new Event("focus")));
  await member.getByRole("link", { name: "Acme Labs", exact: true }).waitFor();
  assert.equal(await member.title(), "Connections · Acme Labs");
  await member.getByRole("button", { name: "Connect Codex", exact: true }).click();
  await member.getByText(`codex mcp add runtap-acme-labs --url '${origin}/mcp'`, { exact: true }).waitFor();
  const renameWhileConnecting = async workspace => {
    await name.fill(workspace);
    await operator.getByRole("button", { name: "Save changes" }).click();
    await operator.getByRole("link", { name: workspace, exact: true }).waitFor();
    await member.evaluate(() => window.dispatchEvent(new Event("focus")));
    await member.getByRole("link", { name: workspace, exact: true, includeHidden: true }).waitFor();
  };
  await renameWhileConnecting("Derive");
  await member.getByText("Already added?", { exact: true }).click();
  await member.getByText("codex mcp login runtap-acme-labs", { exact: true }).waitFor();
  await member.getByRole("button", { name: "Close", exact: true }).click();
  await member.getByRole("button", { name: "Connect Codex", exact: true }).click();
  await member.getByText(`codex mcp add runtap-derive --url '${origin}/mcp'`, { exact: true }).waitFor();
  await member.getByRole("button", { name: "Close", exact: true }).click();
  await renameWhileConnecting("Acme Labs");
  console.log("PASS a returning member sees the renamed workspace and fresh agent suggestion without reloading");
  const created = await member.request.post(origin + "/api/apps", { headers: { Origin: origin }, data: { id: "brief" } });
  assert.equal(created.status(), 201);
  await member.goto(origin + "/apps?app=brief&view=deployments");
  await member.context().grantPermissions(["clipboard-write", "clipboard-read"], { origin });
  await member.getByRole("button", { name: "Copy deploy command", exact: true }).press("Enter");
  await member.getByText("Copied", { exact: true }).waitFor();
  const deploy = await member.evaluate(() => navigator.clipboard.readText());
  assert.equal(deploy, `runtap --host '${origin}' deploy brief`);
  await member.getByText(deploy, { exact: true }).waitFor();
  console.log("PASS copied deployment targets the hosted workspace");

  for (const [role, page, width] of [
    ["operator", operator, 1366],
    ["member", member, 390],
  ]) {
    const identity = await (await page.request.get(origin + "/api/session")).json();
    assert.equal(identity.local_profile, null);
    await page.setViewportSize({ width, height: 844 });
    await page.goto(origin + "/connection");
    const clients = async () => (await page.request.get(origin + "/api/oauth/clients")).json();
    const before = await clients();
    const button = name => page.getByRole("button", { name, exact: true });
    const dialog = page.getByRole("dialog");
    await button("Connect Claude").click();
    await page.getByRole("button", { name: "Copy Server URL", exact: true }).waitFor();
    assert.match(await dialog.innerText(), /runtap-acme-labs/);
    assert.equal(await dialog.getByRole("link").getAttribute("href"), "https://claude.ai/customize/connectors");
    await dialog.getByText(origin + "/mcp", { exact: true }).waitFor();
    assert.equal(await button("Copy Client ID").count(), 0);
    assert.equal(await page.getByRole("button", { name: "Create 12-hour connection" }).count(), 0);
    assert.equal(await page.getByRole("button", { name: "Connect for 30 days" }).count(), 0);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    await page.keyboard.press("Escape");
    assert.equal(await page.getByRole("heading", { name: "CLI sign-ins" }).count(), 0, "Skip empty CLI settings");
    await button("Connect ChatGPT").click();
    await dialog.getByText(origin + "/mcp", { exact:true }).waitFor();
    assert.match(await dialog.innerText(), /runtap-acme-labs/);
    assert.equal(await dialog.getByRole("link").getAttribute("href"), "https://chatgpt.com/plugins");
    await button("Close").click();
    await button("Connect Claude Code").click();
    const command = page.getByText(/claude mcp add --scope user/);
    await command.waitFor();
    const alias = "runtap-acme-labs";
    const login = `claude mcp login ${alias}`;
    assert.equal(await command.textContent(),
      `claude mcp add --scope user --transport http ${alias} '${origin}/mcp' && ${login}`);
    await page.context().grantPermissions(["clipboard-write", "clipboard-read"], { origin });
    await button("Copy command").click();
    await button("Copied").waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), await command.textContent());
    await page.getByText("Already added?", { exact: true }).click();
    await page.getByText(login, { exact: true }).waitFor();
    await dialog.locator("summary").filter({ hasText: "Edit name" }).press("Enter");
    const server = dialog.getByRole("textbox", { name: "Server name" });
    await server.fill("runtap");
    assert.equal(await command.textContent(),
      `claude mcp add --scope user --transport http runtap '${origin}/mcp' && claude mcp login runtap`);
    await page.getByText("claude mcp login runtap", { exact: true }).waitFor();
    await button("Copy sign-in command").click();
    await button("Copied").waitFor();
    assert.equal(await page.evaluate(() => navigator.clipboard.readText()), "claude mcp login runtap");
    await server.fill("Ops Team");
    assert.equal(await command.textContent(),
      `claude mcp add --scope user --transport http runtap-ops-team '${origin}/mcp' && claude mcp login runtap-ops-team`);
    await page.getByText("claude mcp login runtap-ops-team", { exact: true }).waitFor();
    const saved = "runtap-acme-labs-client-deployments-west-coast";
    await server.fill(saved);
    assert.equal(await server.inputValue(), saved);
    assert.equal(await command.textContent(),
      `claude mcp add --scope user --transport http ${saved} '${origin}/mcp' && claude mcp login ${saved}`);
    for (const value of ["東京", "runtap-東京", "runtap-", "東京-runtap", "a".repeat(41)]) {
      await server.fill(value);
      assert.equal(await dialog.getByRole("alert").count(), 1);
      assert.equal(await button("Copy command").count(), 0);
      assert.equal(await dialog.getByText(/claude mcp login/).count(), 0);
    }
    await server.clear();
    await page.getByText(login, { exact: true }).waitFor();
    await dialog.getByText("/mcp", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    assert.ok(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth));
    await page.keyboard.press("Escape");
    await button("Connect Cursor").click();
    const cursor = new URL(await dialog.getByRole("link").getAttribute("href"));
    assert.equal(cursor.searchParams.get("name"), alias);
    await dialog.getByText("Set up manually").click();
    assert.deepEqual(JSON.parse(await dialog.locator("code").last().innerText()),
      { mcpServers: { [alias]: { url: origin + "/mcp" } } });
    await button("Close").click();
    await button("Connect VS Code").click();
    const vscode = new URL(await dialog.getByRole("link").getAttribute("href"));
    assert.deepEqual(JSON.parse(decodeURIComponent(vscode.search.slice(1))), { name: alias, type: "http", url: origin + "/mcp" });
    await dialog.getByText("Set up manually").click();
    await dialog.getByText(/runtap-acme-labs.*Copilot Global/).waitFor();
    await button("Close").click();
    assert.deepEqual(await clients(), before);
    assert.equal(await button("Custom OAuth").count(), 0);
    await page.getByText("Advanced setup", { exact: true }).press("Enter");
    await page.getByRole("button", { name: "Scoped tokens", exact: true }).click();
    await page.getByRole("button", { name: "Connect agent over HTTP", exact: true }).waitFor();
    assert.equal(await page.getByRole("button", { name: "Connect agent over stdio" }).count(), 0);
    const nav = page.getByRole("navigation", { name: "Workspace", exact: true });
    if (width < 961) await page.getByRole("button", { name: "Toggle navigation" }).click();
    await nav.getByRole("link", { name: "Your profile" }).waitFor();
    assert.equal(await nav.getByRole("link", { name: "Workspace", exact: true }).count(), role === "member" ? 0 : 1);
    const session = await (await page.request.get(origin + "/api/session")).json();
    assert.equal(session.subject, role === "operator" ? operatorId : memberId);
    if (screens) await page.screenshot({ path: join(screens, role + "-connections.png") });
    await nav.getByRole("button", { name: "Sign out", exact: true }).click();
    await page.getByText("You’re signed out.").waitFor();
    assert.equal((await page.request.get(origin + "/api/session")).status(), 401);
    if (screens) await page.screenshot({ path: join(screens, role + "-signed-out.png") });
    console.log("PASS hosted navigation, role links and sign out", role);
    console.log("PASS hosted loopback HTTPS", role, width, "Chat connector, Code command, HTTP only");
  }
}, { operatorLabel: "Taylor", memberLabel: "Taylor" });

async function sharedRegistration(origin, operator, member, operatorId, memberId) {
  const name = "Shared desktop client";
  const redirect = "http://localhost:48170/callback";
  const response = await operator.request.post(origin + "/oauth/register", {
    data: { client_name: name, redirect_uris: [redirect], token_endpoint_auth_method: "none" },
  });
  assert.equal(response.status(), 201);
  const { client_id } = await response.json();
  const resource = origin + "/mcp";
  const connect = async (page, port, subject) => {
    const code_verifier = randomBytes(32).toString("base64url");
    const code_challenge = createHash("sha256").update(code_verifier).digest("base64url");
    const redirect_uri = "http://localhost:" + port + "/callback";
    const query = new URLSearchParams({
      client_id, resource, redirect_uri, code_challenge, code_challenge_method: "S256", response_type: "code",
    });
    await page.route(redirect_uri + "?*", route => route.fulfill({ body: "Connected" }));
    await page.goto(origin + "/oauth/authorize?" + query);
    assert.equal(await page.getByText(redirect_uri, { exact: true }).isVisible(), false);
    await page.getByText("Return to an app on this device", { exact: true }).click();
    await page.getByText(redirect_uri, { exact: true }).waitFor();
    assert.equal(await page.locator("bdi").filter({hasText:"Taylor"}).innerText(), "Taylor · " + subject.slice(0,8));
    await page.getByText("Personal account access is blocked for this client.", { exact: true }).waitFor();
    await page.getByRole("button", { name: "Allow", exact: true }).click();
    await page.waitForURL(url => url.origin + url.pathname === redirect_uri);
    const code = new URL(page.url()).searchParams.get("code");
    const exchanged = await page.request.post(origin + "/oauth/token", {
      form: { grant_type: "authorization_code", client_id, code, code_verifier, resource, redirect_uri },
    });
    assert.equal(exchanged.status(), 200);
    const { refresh_token } = await exchanged.json();
    assert.deepEqual(await (await page.request.get(origin + "/api/oauth/clients")).json(), []);
    const settings = await (await page.request.get(origin + "/api/mcp/grants")).json();
    assert.equal(settings.length, 1);
    assert.equal(settings[0].client, name);
    assert.equal(settings[0].automatic, true);
    return {
      policy: origin + "/api/oauth/clients/" + settings[0].id,
      grant: origin + "/api/mcp/grants/" + settings[0].id,
      renew: () => page.request.post(origin + "/oauth/token", {
        form: { grant_type: "refresh_token", client_id, resource, refresh_token },
      }),
    };
  };
  const [first, second] = await Promise.all([connect(operator, 48171, operatorId), connect(member, 48172, memberId)]);
  await steadyChooser(operator, origin);
  assert.notEqual(first.policy, second.policy);
  assert.equal((await operator.request.get(first.policy + "/accounts")).status(), 200);
  assert.equal((await member.request.get(second.policy + "/accounts")).status(), 200);
  assert.equal((await member.request.get(first.policy + "/accounts")).status(), 404);
  assert.equal((await operator.request.get(second.policy + "/accounts")).status(), 404);
  const headers = { Origin: origin };
  assert.equal((await operator.request.delete(first.policy, { headers })).status(), 403);
  assert.equal((await operator.request.delete(first.grant, { headers })).status(), 204);
  assert.equal((await operator.request.get(first.policy + "/accounts")).status(), 404);
  assert.equal((await first.renew()).status(), 400);
  assert.equal((await second.renew()).status(), 200);
  assert.equal((await member.request.delete(second.grant, { headers })).status(), 204);
  console.log("PASS one public client, simultaneous member consent, isolated account policies and independent revocation");
}
