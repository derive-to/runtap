import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { join } from "node:path";

const button = (page, name) => page.getByRole("button", { name, exact: true });
const read = (page, path) => page.evaluate(async path => {
  const response = await fetch("/api/" + path);
  if (!response.ok) throw Error(path + ": " + response.status);
  return response.json();
}, path);

async function capture(page, name) {
  const dir = process.env.RUNTAP_DASHBOARD_SCREENSHOTS;
  if (!dir) return;
  assert.equal(await page.locator('input[type="password"]:visible').count(), 0);
  await page.screenshot({ path: join(dir, "slack-" + name + ".png"), fullPage: true, animations: "disabled" });
}

export async function slackConsent(origin, page, member) {
  const access = origin + "/apps?app=chat&view=access";
  const client = "slack-browser-" + randomBytes(8).toString("hex");
  const permissions = page.getByRole("list", { name: "Slack permissions" });
  const savedAccount = button(page, "Review saved account");
  const choose = name => permissions.getByRole("checkbox", { name, exact: true }).check();
  const scopes = ["channels:history", "channels:read", "chat:write", "groups:history",
    "groups:read", "im:history", "im:read", "users:read"];

  async function connect(expected, action, screenshot) {
    await button(page, action).waitFor();
    assert.equal(await button(page, "Set up for workspace").count(), 0);
    await capture(page, screenshot);
    await button(page, action).click();
    const approve = page.getByRole("link", { name: "Authorize fixture account" });
    await approve.waitFor();
    const query = new URL(page.url()).searchParams;
    assert.equal(query.get("client_id"), client);
    assert.deepEqual(query.getAll("scope"), [expected.join(",")]);
    await approve.click();
    await page.getByText("Your account is connected.", { exact: true }).waitFor();
    await page.getByRole("link", { name: "Return to app access" }).click();
    await button(page, "Manage permissions").waitFor();
    await page.getByText("Connected", { exact: true }).first().waitFor();
  }

  async function linked(titles, grants = titles.length) {
    await button(page, "Manage permissions").waitFor();
    await page.getByRole("heading", { name: "Acme Labs", exact: true }).waitFor();
    assert.equal(await button(page, "More actions").count(), 1);
    for (const title of titles) await permissions.getByText(title, { exact: true }).waitFor();
    assert.equal(await permissions.getByRole("listitem").count(), titles.length);
    assert.equal(await permissions.getByRole("button").count(), 0);
    assert.equal(await permissions.getByRole("checkbox").count(), 0);
    const accounts = await read(page, "accounts");
    assert.equal(accounts.length, 1);
    const [bot] = accounts;
    assert.equal(bot.label, "Slack");
    assert.equal(bot.grants.length, grants);
    for (const slot of ["slack", "publishing", "reactions"]) {
      const link = await read(page, "apps/chat/accounts/" + slot);
      if (slot === "reactions" && titles.length === 2) assert.equal(link, null);
      else assert.equal(link.id, bot.id);
    }
    const { clients } = await read(page, "provider-oauth/clients");
    assert.equal(clients.length, 1);
    return { bot: bot.id, setup: clients[0].id };
  }

  await page.goto(access);
  const initial = ["Read conversations", "Post and edit messages"];
  for (const title of initial) await choose(title);
  await button(page, "Set up for workspace").waitFor();
  await capture(page, "permissions");
  await button(page, "Set up for workspace").click();
  const form = page.locator("#provider-client-form");
  await form.getByLabel("Client ID", { exact: true }).fill(client);
  await form.getByLabel("Client secret", { exact: true }).fill("fixture");
  await button(form, "Save setup").click();
  assert.equal(await page.getByText("Slack requires HTTPS.", { exact: true }).count(), 0);
  await connect(scopes, "Connect Slack", "review");
  const original = await linked(initial);
  await capture(page, "connected");

  await button(page, "Manage permissions").click();
  await choose("Add reactions");
  await button(page, "Review Slack setup").click();
  assert.equal(await page.getByRole("combobox", { name: "Account", exact: true }).count(), 0);
  await button(form, "Save setup").waitFor();
  assert.equal(await form.getByLabel("Client secret", { exact: true }).count(), 0);
  await button(form, "Save setup").click();
  await connect([...scopes, "reactions:write"].sort(), "Update Slack access", "upgrade");
  assert.deepEqual(await linked([...initial, "Add reactions"]), original);
  await capture(page, "expanded");
  await button(page, "Manage permissions").click();
  await permissions.getByRole("checkbox", { name: "Add reactions" }).uncheck();
  await capture(page, "edit");
  await button(page, "Save permissions").click();
  assert.deepEqual(await linked(initial, 3), original);
  assert.equal(await savedAccount.count(), 0);
  await button(page, "Manage permissions").click();
  await choose("Add reactions");
  await button(page, "Save permissions").click();
  assert.deepEqual(await linked([...initial, "Add reactions"]), original);
  await button(page, "More actions").click();
  await button(page, "Switch connection").waitFor();
  await button(page, "Reconnect").waitFor();
  await button(page, "Unlink account").click();
  await page.getByRole("heading", { name: "Unlink account?", exact: true }).waitFor();
  await button(page, "Unlink account").waitFor();
  await page.getByText("The account stays saved in Runtap.", { exact: false }).waitFor();
  await capture(page, "unlink");
  await button(page, "Cancel").click();
  assert.deepEqual(await linked([...initial, "Add reactions"]), original);
  assert.equal(new URL(page.url()).searchParams.get("purpose"), "slack");
  await button(page, "Manage permissions").click();
  await permissions.getByRole("checkbox", { name: initial[0] }).uncheck();
  await button(page, "Save permissions").click();
  await button(page, "Manage permissions").waitFor();
  assert.equal(await read(page, "apps/chat/accounts/slack"), null);
  for (const slot of ["publishing", "reactions"]) {
    assert.equal((await read(page, "apps/chat/accounts/" + slot)).id, original.bot);
  }
  await page.reload();
  await button(page, "Manage permissions").waitFor();
  assert.equal(await permissions.getByRole("checkbox").count(), 0);

  await member.goto(access + "&purpose=slack");
  await member.getByText("Ask an app editor to check the shared account.", { exact: true }).waitFor();
  assert.equal(await member.getByRole("list", { name: "Slack permissions" }).count(), 0);
  assert.equal(await member.getByText("Acme Labs", { exact: true }).count(), 0);
  console.log("PASS one Slack bot and setup, two reviewed consents, three editor-managed permissions");

  const all = [...initial, "Add reactions"];
  async function unlink() {
    const purpose = new URL(page.url()).searchParams.get("purpose");
    await button(page, "More actions").click();
    await button(page, "Unlink account").click();
    await page.getByRole("heading", { name: "Unlink account?", exact: true }).waitFor();
    await button(page, "Unlink account").click();
    await page.getByRole("heading", { name: "Shared Slack connection" }).waitFor();
    assert.equal(new URL(page.url()).searchParams.get("purpose"), purpose);
    assert.deepEqual(await permissions.locator(":checked").evaluateAll(items => items.map(item => item.value)), purpose ? [purpose] : []);
    for (const title of all) await choose(title);
    for (const slot of ["slack", "publishing", "reactions"]) {
      assert.equal(await read(page, "apps/chat/accounts/" + slot), null);
    }
  }
  await unlink();
  assert.ok((await read(page, "accounts")).some(account => account.id === original.bot));
  const use = button(page, "Use saved connection");
  await use.waitFor();
  await page.getByText("Acme Labs", { exact: true }).waitFor();
  assert.equal(await page.locator("#link-account").getByRole("combobox").count(), 0);
  await savedAccount.waitFor();
  await capture(page, "saved");
  await savedAccount.click();
  const removal = page.getByRole("dialog", { name: "Remove Slack from Runtap?" });
  await removal.getByText("No current app links found.").waitFor();
  await removal.getByText("To revoke consent as well, use the provider’s settings.").waitFor();
  await capture(page, "saved-review");
  await button(removal, "Cancel").click();
  assert.deepEqual((await read(page, "accounts")).map(account => account.id), [original.bot]);
  await button(page, "Connect another").click();
  await page.getByLabel("Connection name", { exact: true }).waitFor();
  await button(page, "Change").click();
  await use.press("Enter");
  assert.deepEqual(await linked(all), original);
  assert.equal(await savedAccount.count(), 0);
  console.log("PASS restored the named Slack connection with one keyboard action and no new provider authorization");

  await member.goto(origin + "/apps?app=team-slack&view=access");
  const setup = member.getByRole("link", { name: "this setup link" });
  const review = page.getByRole("heading", { name: "Review Slack setup" });
  await member.getByRole("checkbox", { name: "Post and edit messages", exact: true }).check();
  await page.goto(await setup.getAttribute("href"));
  await review.waitFor();
  await form.getByText("chat:write", { exact: true }).waitFor();
  const audience = form.getByLabel("Who can connect");
  await audience.selectOption("everyone");
  const refreshed = await page.waitForResponse(r => new URL(r.url()).pathname === "/api/apps");
  await refreshed.finished();
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  assert.equal(await audience.inputValue(), "everyone");
  await button(form, "Cancel").click();
  await permissions.waitFor();
  assert.equal(await read(page, "apps/team-slack/accounts/publishing"), null);
  for (const name of ["Read conversations", "Add reactions"]) {
    await member.getByRole("checkbox", { name, exact: true }).check();
  }
  await page.goto(await setup.getAttribute("href"));
  await review.waitFor();
  await form.getByText([...scopes, "reactions:write"].sort().join(", "), { exact: true }).waitFor();
  await audience.selectOption("everyone");
  await button(form, "Save setup").click();
  await permissions.waitFor();
  for (const slot of ["slack", "publishing", "reactions"]) {
    assert.equal(await read(page, "apps/team-slack/accounts/" + slot), null);
  }
  await button(member, "Check again").click();
  await button(member, "Connect Slack").click();
  await member.getByRole("link", {name: "Authorize fixture account"}).click();
  await member.getByText("Your account is connected.", {exact: true}).waitFor();
  const [teamBot] = await read(member, "accounts");
  assert.notEqual(teamBot.id, original.bot);
  assert.equal(teamBot.grants.length, 3);
  console.log("PASS single and combined setup links preserve review across refresh without connecting the administrator’s account");

  await page.goto(origin + "/accounts");
  await page.getByText("Provider setup", {exact:true}).click();
  await button(page, "Edit slack.com").click();
  const replacement = "slack-browser-" + randomBytes(8).toString("hex");
  await form.getByLabel("Client ID", {exact:true}).fill(replacement);
  await form.getByLabel("Client secret", {exact:true}).fill("fixture");
  await button(form, "Save OAuth client").click();
  await page.getByText("OAuth client saved.", {exact:true}).waitFor();
  const unrelated = await read(page, "provider-oauth/clients");
  assert.equal(unrelated.clients[0].client_id, replacement);
  await page.goto(access);
  await button(page, "More actions").click();
  await button(page, "Reconnect").click();
  await button(page, "Review Slack setup").click();
  await button(form, "Save setup").waitFor();
  assert.equal(await form.getByLabel("Provider setup", {exact:true}).count(), 0);
  await form.getByLabel("Client ID", {exact:true}).waitFor();
  await button(form, "Cancel").click();
  await member.goto(origin + "/apps?app=team-slack&view=access");
  await button(member, "More actions").click();
  await button(member, "Reconnect").click();
  await page.goto(await setup.getAttribute("href"));
  await review.waitFor();
  await form.getByLabel("Client ID", {exact:true}).waitFor();
  assert.equal(await form.getByLabel("Provider setup", {exact:true}).count(), 0);
  await form.getByLabel("Client ID", {exact:true}).fill(replacement);
  await form.getByLabel("Client secret", {exact:true}).fill("fixture");
  await button(form, "Save setup").click();
  await form.getByText(/Use the Slack app that issued/).waitFor();
  assert.deepEqual(await read(page, "provider-oauth/clients"), unrelated);
  console.log("PASS bot renewal and administrator handoff exclude an unrelated Slack app with an identical callback");

  await page.goto(access + "&purpose=slack");
  await unlink();
  await button(page, "Connect another").click();
  await page.getByLabel("Connection name", { exact: true }).fill("Team updates");
  await button(page, "Connect Slack").click();
  await page.getByRole("link", { name: "Authorize fixture account" }).waitFor();
  assert.equal(new URL(page.url()).searchParams.get("client_id"), replacement);
  await page.getByRole("link", { name: "Authorize fixture account" }).click();
  await page.getByRole("link", { name: "Return to app access" }).click();
  await page.getByRole("heading", { name: "Acme Labs · Team updates", exact: true }).waitFor();
  const second = (await read(page, "apps/chat/accounts/slack")).id;
  assert.notEqual(second, original.bot);
  await unlink();
  const connections = page.getByRole("combobox", { name: "Slack connection", exact: true });
  assert.equal(await connections.inputValue(), "choose");
  assert.equal(await use.count(), 0);
  await capture(page, "multiple");
  await connections.selectOption({ label: "Acme Labs · Team updates" });
  await connections.selectOption({ label: "Acme Labs" });
  await use.click();
  await button(page, "Manage permissions").waitFor();
  for (const slot of ["slack", "publishing", "reactions"]) {
    assert.equal((await read(page, "apps/chat/accounts/" + slot)).id, original.bot);
  }
  console.log("PASS two Slack apps on one workspace stay distinct and only the selected account is linked");

  await page.goto(origin + "/accounts");
  await button(page, "Rename Team updates").click();
  await page.getByLabel("New account name", { exact: true }).fill("Slack");
  await button(page, "Rename").click();
  for (const id of [original.bot, second]) await button(page, "Rename Slack · " + id.slice(0, 8)).waitFor();
  await page.goto(access);
  await button(page, "More actions").click();
  await button(page, "Switch connection").click();
  const name = id => "Acme Labs · " + id.slice(0, 8);
  await connections.waitFor();
  await page.getByText(name(original.bot), { exact: true }).waitFor();
  assert.deepEqual(await connections.locator("option").allTextContents(), ["Choose a connection", name(second), "Connect another"]);
  await connections.selectOption({label: name(second)});
  await capture(page, "switch-same-name");
  await button(page, "Switch connection").click();
  await button(page, "Manage permissions").waitFor();
  for (const slot of ["slack", "publishing", "reactions"]) {
    assert.equal((await read(page, "apps/chat/accounts/" + slot)).id, second);
  }
  await unlink();
  await connections.waitFor();
  for (const id of [original.bot, second]) await connections.selectOption({label: name(id)});
  await capture(page, "same-name");
  console.log("PASS identically named Slack connections keep the same reference during switching and reuse as in Connections");
  for (const title of ["Post and edit messages", "Add reactions"]) {
    await permissions.getByRole("checkbox", { name: title }).uncheck();
  }
  await use.click();
  await button(page, "Manage permissions").waitFor();
  assert.equal((await read(page, "apps/chat/accounts/slack")).id, second);
  await page.goto(access + "&purpose=publishing");
  await connections.waitFor();
  assert.equal(await connections.inputValue(), "choose");
  await connections.selectOption({label: name(original.bot)});
  await capture(page, "missing-permission");
  await use.click();
  await button(page, "Manage permissions").first().waitFor();
  assert.equal((await read(page, "apps/chat/accounts/slack")).id, second);
  assert.equal((await read(page, "apps/chat/accounts/publishing")).id, original.bot);
  assert.equal(await read(page, "apps/chat/accounts/reactions"), null);
  console.log("PASS a missing permission can reuse a second connection without moving existing permissions");

  await page.goto(origin + "/accounts");
  await button(page, "Rename Slack · " + second.slice(0, 8)).click();
  await page.getByLabel("New account name", { exact: true }).fill("Acme Labs");
  await button(page, "Rename").click();
  await button(page, "Rename Acme Labs").waitFor();
  await button(page, "Rename Slack").waitFor();
  await page.goto(access + "&purpose=reactions");
  await connections.waitFor();
  assert.equal(await connections.inputValue(), "choose");
  const choices = await connections.locator("option").allTextContents();
  assert.ok(choices.includes("Acme Labs") && choices.includes("Acme Labs · Slack"), JSON.stringify(choices));
  await connections.selectOption({label: "Acme Labs · Slack"});
  await capture(page, "workspace-nickname");
  await use.click();
  await button(page, "Manage permissions").first().waitFor();
  assert.equal((await read(page, "apps/chat/accounts/reactions")).id, original.bot);
  assert.equal((await read(page, "apps/chat/accounts/slack")).id, second);
  console.log("PASS a nickname matching the workspace stays distinct from the default Slack account");

  await page.goto(origin + "/apps?app=team-slack&view=access");
  await button(page, "More actions").click();
  await button(page, "Unlink account").click();
  await page.getByRole("heading", { name: "Unlink account?", exact: true }).waitFor();
  await button(page, "Unlink account").click();
  await page.getByRole("heading", { name: "Shared Slack connection" }).waitFor();
  assert.equal(await savedAccount.count(), 0);
  assert.equal((await read(member, "accounts/" + teamBot.id + "/impact")).unlinked, true);
  console.log("PASS only the account owner can review a saved Slack account after its last unlink");
}
