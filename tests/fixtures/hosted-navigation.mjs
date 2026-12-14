import assert from "node:assert/strict";
import { mkdir } from "node:fs/promises";
import { join, resolve } from "node:path";
import { hosted } from "./hosted.mjs";

const screens = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
if (screens) await mkdir(screens, { recursive: true });
await hosted(resolve(process.argv[2]), async ({ member, operator, memberId, operatorId, origin }) => {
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
    await page.getByRole("button", { name: "Connect Claude Desktop", exact: true }).click();
    await page.getByRole("button", { name: "Copy Server URL", exact: true }).waitFor();
    await page.getByRole("button", { name: "Copy Client ID", exact: true }).waitFor();
    assert.equal(await page.getByRole("button", { name: "Create 12-hour connection" }).count(), 0);
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    await page.getByRole("button", { name: "Connect Claude Code", exact: true }).click();
    const command = page.getByText(/claude mcp add --scope user/);
    await command.waitFor();
    const id = await page.getByRole("list", { name: "Registered HTTP clients" })
      .getByRole("listitem").filter({ hasText: "Claude Code" }).locator("code").textContent();
    const alias = "runtap-" + id.slice(0, 8);
    const login = `claude mcp login ${alias} && claude mcp get ${alias}`;
    assert.equal(await command.textContent(),
      `claude mcp add --scope user --transport http --client-id ${id} --callback-port 36297 ${alias} '${origin}/mcp' && ${login}`);
    await page.getByText(`Start a new chat when the final status in Terminal is Connected. If you see Needs authentication, open /mcp in Claude Code, select ${alias} and sign in.`, { exact: true }).waitFor();
    await page.getByText("Already added?", { exact: true }).click();
    await page.getByText(login, { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width);
    await page.getByRole("button", { name: "Scoped tokens", exact: true }).click();
    await page.getByRole("button", { name: "Connect agent over HTTP", exact: true }).waitFor();
    assert.equal(await page.getByRole("button", { name: "Connect agent over stdio" }).count(), 0);
    const nav = page.getByRole("navigation", { name: "Workspace", exact: true });
    if (width < 961) await page.getByRole("button", { name: "Toggle navigation" }).click();
    await nav.getByRole("link", { name: "Your profile" }).waitFor();
    assert.equal(await nav.getByRole("link", { name: "Members & groups" }).count(), role === "member" ? 0 : 1);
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
});
