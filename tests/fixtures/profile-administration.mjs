import assert from "node:assert/strict";
import { join } from "node:path";
import { DatabaseSync } from "node:sqlite";

const exact = { exact: true };
const button = (page, name) => page.getByRole("button", { name, ...exact });

export async function verifyProfileAdministration({ browser, operator, origin, api, signUp, profile }) {
  await operator.goto(origin + "/workspace");
  await operator.getByLabel("Name", exact).fill("Profile fixture");
  await operator.getByLabel("Invitation role", exact).selectOption("admin");
  await button(operator, "Create invitation").click();
  const invite = operator.locator("#invite-link").filter({ hasText: /^https:\/\// });
  await invite.waitFor();
  const credentials = {};
  const member = await signUp(await invite.textContent(), credentials);
  const identity = await (await api(member, origin, "/api/session", "GET")).json();
  const owner = await (await api(operator, origin, "/api/session", "GET")).json();
  assert.equal(identity.role, "admin");
  await api(member, origin, "/api/members", "GET");
  await api(member, origin, `/api/members/${owner.subject}`, "PATCH", { role: "member" }, 403);
  await api(member, origin, `/api/members/${identity.subject}`, "PATCH", { role: "member" }, 403);
  await api(member, origin, `/api/members/${identity.subject}`, "DELETE", undefined, 403);
  const pending = await (await api(member, origin, "/api/members", "POST", {
    label: "Pending admin invite", role: "admin",
  }, 201)).json();
  const protectedGroup = await (await api(operator, origin, "/api/groups", "POST", {
    name: "Protected release editors",
  }, 201)).json();
  const ordinaryGroup = await (await api(member, origin, "/api/groups", "POST", {
    name: "Ordinary fixture group",
  }, 201)).json();
  await api(operator, origin, `/api/apps/ledger/groups/${protectedGroup.id}`, "PUT", { role: "editor" }, 204);
  await api(member, origin, `/api/groups/${protectedGroup.id}/members/${identity.subject}`, "PUT", undefined, 404);
  await api(member, origin, `/api/groups/${protectedGroup.id}/members/${owner.subject}`, "PUT", undefined, 404);
  await api(member, origin, `/api/groups/${protectedGroup.id}`, "DELETE", undefined, 404);
  await api(member, origin, `/api/groups/${ordinaryGroup.id}/members/${identity.subject}`, "PUT", undefined, 204);
  const similar = ["team-ledger", "team_ledger"];
  for (const id of similar) {
    await api(operator, origin, "/api/apps", "POST", { id }, 201);
    await api(operator, origin, `/api/apps/${id}/groups/${protectedGroup.id}`, "PUT", { role: "user" }, 204);
  }
  const inspect = await operator.context().newPage();
  await inspect.goto(origin + "/workspace?view=groups&group=" + protectedGroup.id);
  const links = inspect.locator("#group-list a");
  await links.first().waitFor();
  assert.equal(await links.count(), 3);
  const titles = (await links.allInnerTexts()).map(s => s.trim());
  assert.equal(new Set(titles).size, 3, "Similar app names stay distinct in a membership review");
  await links.filter({ hasText: /^ledger\s*$/i }).click();
  assert.equal(await inspect.locator("#share-group-choice").inputValue(), protectedGroup.id);
  assert.equal(await inspect.locator("#share-group-role").inputValue(), "editor");
  const membership = "/api/groups/" + protectedGroup.id + "/members/";
  const invitation = await api(operator, origin, "/api/members", "POST", { label: "App editor" }, 201);
  const teammate = await signUp((await invitation.json()).link);
  const editor = (await (await api(teammate, origin, "/api/session", "GET")).json()).subject;
  await api(operator, origin, "/api/members", "POST", { label: "App editor" }, 201);
  const grant = "/api/apps/ledger/members/" + editor;
  await api(operator, origin, grant, "PUT", { role: "editor" }, 204);
  const preview = inspect.locator("#group-impact");
  const roleField = inspect.locator("#share-group-role");
  const staleNotice = "Access changed. Review the updated permissions before continuing.";
  await inspect.locator("#share-group-choice").selectOption(ordinaryGroup.id);
  assert.equal(await roleField.inputValue(), "");
  const unassigned = "/api/apps/ledger/groups/" + ordinaryGroup.id;
  await inspect.locator("#share-member").selectOption(identity.subject);
  const memberAccess = inspect.locator("#member-access");
  await memberAccess.getByText("No access to this app.", exact).waitFor();
  await roleField.selectOption("user");
  await api(operator, origin, unassigned, "PUT", { role: "editor" }, 204);
  const staleWrite = inspect.waitForResponse(response => response.url().endsWith(unassigned) && response.request().method() === "PUT");
  await button(inspect, "Update group access").click();
  assert.equal((await staleWrite).status(), 412, "A new grant must never downgrade another operator's edit");
  await inspect.getByText(staleNotice, exact).waitFor();
  await inspect.locator('#share-group-role option[value="editor"]:checked').waitFor({ state: "attached" });
  await memberAccess.getByText("Can edit and deploy via Ordinary fixture group.", exact).waitFor();
  await roleField.selectOption("user");
  await preview.getByText("Profile fixture", exact).waitFor();
  await api(operator, origin, unassigned, "PUT", { role: null }, 204);
  await button(inspect, "Update group access").click();
  await memberAccess.getByText("No access to this app.", exact).waitFor();
  assert.equal(await roleField.inputValue(), "");
  assert.equal(await inspect.locator("#group-share-status").innerText(), staleNotice);
  for (const id of [identity.subject, editor]) await api(operator, origin, membership + id, "PUT", undefined, 204);
  await inspect.locator("#share-group-choice").selectOption(protectedGroup.id);
  await roleField.selectOption("");
  await preview.getByText("Profile fixture", exact).waitFor();
  assert.ok(await preview.getByText("App editor · " + editor.slice(0, 8), exact).isVisible());
  await preview.getByText("Loses access", exact).waitFor();
  await preview.getByText("Can still edit and deploy via direct access", exact).waitFor();
  await api(operator, origin, grant, "PUT", { role: "user" }, 204);
  await button(inspect, "Update group access").click();
  await inspect.getByText(staleNotice, exact).waitFor();
  await api(teammate, origin, "/api/apps/ledger/source", "GET");
  await roleField.selectOption("user");
  await preview.getByText("Loses editing · Can still run tools through this group", exact).waitFor();
  await preview.getByText("Loses editing · Can still run tools via direct access", exact).waitFor();
  await button(inspect, "Update group access").click();
  await inspect.getByText("Group access updated.", exact).waitFor();
  await api(teammate, origin, "/api/apps/ledger/source", "GET", undefined, 404);
  await api(operator, origin, grant, "PUT", { role: null }, 204);
  for (const id of [identity.subject, editor]) await api(operator, origin, membership + id, "DELETE", undefined, 204);
  await api(operator, origin, membership + editor, "PUT", undefined, 204);
  await inspect.locator("#share-member").selectOption(editor);
  await memberAccess.getByText("Can run tools via Protected release editors.", exact).waitFor();
  await roleField.selectOption("");
  await preview.getByText("App editor · " + editor.slice(0, 8), exact).waitFor();
  await api(operator, origin, "/api/members/" + editor, "DELETE", undefined, 204);
  await button(inspect, "Update group access").click();
  await inspect.getByText(staleNotice, exact).waitFor();
  await inspect.locator('#share-member:enabled').waitFor();
  assert.equal(await inspect.locator("#share-member").inputValue(), "");
  assert.equal(await memberAccess.innerText(), "");
  await api(operator, origin, "/api/apps/ledger/groups/" + protectedGroup.id, "PUT", { role: "editor" }, 204);
  console.log("PASS group role review distinguishes overlapping grants, rejects stale changes and applies a reviewed downgrade");
  await inspect.close();
  for (const id of similar) {
    const cleanup = await api(operator, origin, "/api/apps/" + id, "DELETE", undefined, 200);
    assert.deepEqual(await cleanup.json(), { provider_cleanup: 0 });
  }
  await member.goto(origin + "/workspace?view=groups&group=" + protectedGroup.id);
  const protectedCard = member.locator(".directory-group").filter({ has: member.getByRole("heading", { name: "Protected release editors", ...exact }) });
  await protectedCard.getByText("Only the operator can change membership in groups that grant access.", exact).waitFor();
  assert.equal(await member.getByRole("button", { name: "Delete Protected release editors", ...exact }).count(), 0);

  const db = new DatabaseSync(join(profile, "host.sqlite"));
  const registration = "ab".repeat(32);
  try {
    db.prepare(`INSERT INTO provider_oauth_clients
      VALUES (?,?,'Retirement fixture','https://fixture.invalid','https://fixture.invalid/authorize',
        'https://fixture.invalid/token','fixture-public','none',NULL,NULL,0,1)`).run(registration, identity.subject);
    db.prepare(`INSERT INTO provider_oauth_client_access(client,resource,scopes,audience)
      VALUES (?, 'https://fixture.invalid','[]','everyone')`).run(registration);
  } finally { db.close(); }
  const clients = async page => (await (await api(page, origin, "/api/provider-oauth/clients", "GET")).json()).clients;
  assert.ok((await clients(operator)).some(client => client.id === registration));
  await operator.reload();
  const role = operator.getByLabel("Role for Profile fixture", exact);
  await role.waitFor();
  assert.equal(await role.inputValue(), "admin");
  const demoted = operator.waitForResponse(response => response.url().endsWith(`/api/members/${identity.subject}`) &&
    response.request().method() === "PATCH");
  await role.selectOption("member");
  assert.equal((await demoted).status(), 204);
  assert.ok(!(await clients(operator)).some(client => client.id === registration));
  const ownClient = (await clients(member)).find(client => client.id === registration);
  assert.equal(ownClient.access[0].audience.type, "private");
  await api(member, origin, "/api/members", "GET", undefined, 403);
  const oldInvite = new URLSearchParams(new URL(pending.link).hash.slice(1));
  await api(operator, origin, "/api/enroll", "POST", {
    subject: oldInvite.get("enroll"), key: oldInvite.get("invite"),
  }, 401);
  await api(member, origin, "/api/groups", "GET", undefined, 404);
  await api(member, origin, "/api/instance", "PUT", { name: "Denied" }, 403);

  await member.goto(origin + "/connection?view=profile");
  await member.getByRole("heading", { name: "Your profile", ...exact }).waitFor();
  await member.getByLabel("Display name", exact).fill("Fixture renamed");
  await button(member, "Save name").click();
  await member.getByText("Name saved.", exact).waitFor();
  await member.reload();
  await member.getByText("Signed in as Fixture renamed.", exact).waitFor();
  assert.equal(await member.getByLabel("Display name", exact).inputValue(), "Fixture renamed");

  const otherContext = await browser.newContext({ ignoreHTTPSErrors: true });
  const other = await otherContext.newPage();
  async function otherSignIn(key, status) {
    const response = await other.request.post(origin + "/api/sign-in", {
      data: { subject: identity.subject, key },
      headers: { Origin: origin, "User-Agent": "Runtap fixture API client" },
    });
    assert.equal(response.status(), status);
  }
  try {
    await otherSignIn(credentials.key, 204);
    await member.reload();
    const active = member.getByRole("list", { name: "Active sessions", ...exact });
    const otherSession = active.getByRole("button", { name: /^Sign out API client session/ });
    await otherSession.waitFor();
    const owned = await (await api(member, origin, "/api/profile", "GET")).json();
    assert.equal(owned.sessions.length, 2);
    const remote = owned.sessions.find(session => !session.current);
    assert.ok(remote && remote.device === "API client");
    const current = owned.sessions.find(session => session.current);
    await api(operator, origin, `/api/profile/sessions/${remote.id}`, "DELETE", undefined, 403);
    await api(member, origin, `/api/profile/sessions/${current.id}`, "DELETE", undefined, 403);
    await otherSession.click();
    await member.getByText("Session signed out.", exact).waitFor();
    await api(other, origin, "/api/session", "GET", undefined, 401);
    await api(member, origin, "/api/session", "GET");

    await otherSignIn(credentials.key, 204);
    const keyField = member.getByLabel("Current sign-in key", exact);
    await keyField.fill("0".repeat(64));
    await button(member, "Create new sign-in key").click();
    await member.getByText("The current sign-in key did not match.", exact).waitFor();
    await keyField.fill(credentials.key);
    await button(member, "Create new sign-in key").click();
    await member.getByText("New sign-in key created.", exact).waitFor();
    const replacement = await member.locator("#new-sign-in-key").inputValue();
    assert.match(replacement, /^[a-f0-9]{64}$/);
    assert.ok(replacement !== credentials.key);
    await api(other, origin, "/api/session", "GET");
    await otherSignIn(credentials.key, 401);
    await otherSignIn(replacement, 204);
    await member.reload();
    await button(member, "Sign out other sessions").click();
    await member.getByText("Other sessions signed out.", exact).waitFor();
    await api(other, origin, "/api/session", "GET", undefined, 401);
    await api(member, origin, "/api/session", "GET");
  } finally {
    await otherContext.close();
  }

  await operator.getByRole("link", { name: "General", ...exact }).click();
  assert.equal(await operator.getByLabel("URL slug", exact).count(), 0);
  await operator.getByLabel("Workspace name", exact).fill("Fixture Research");
  await button(operator, "Save changes").click();
  await operator.getByText("Workspace name saved.", exact).waitFor();
  await operator.getByRole("link", { name: "Fixture Research", ...exact }).waitFor();
  const workspace = await (await api(operator, origin, "/api/instance", "GET")).json();
  assert.equal(workspace.name, "Fixture Research");
  assert.equal("slug" in workspace, false);
  await api(operator, origin, "/instance/runtap", "GET", undefined, 404);
  await api(operator, origin, "/instance/fixture-research", "GET", undefined, 404);
  await api(operator, origin, "/api/instance", "PUT", { name: "Rejected", slug: "old" }, 422);

  await operator.getByLabel("Upload icon", exact).setInputFiles({
    name: "icon.png", mimeType: "image/png",
    buffer: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNo0N8AAAKSAWA9PR/lAAAAAElFTkSuQmCC", "base64"),
  });
  await operator.getByText("Icon saved.", exact).waitFor();
  await operator.waitForFunction(() => document.querySelector("#instance-icon").naturalWidth === 1);
  await member.goto(origin + "/workspace");
  await member.waitForURL(origin + "/apps");
  assert.equal(await member.getByRole("link", { name: "Workspace", ...exact }).count(), 0);
  await member.getByRole("link", { name: "Fixture Research", ...exact }).waitFor();
  await member.locator("#instance-icon").waitFor();
  await member.route("**/api/instance/icon?*", route => route.fulfill({ status: 404 }));
  await member.reload();
  await member.getByRole("link", { name: "Fixture Research", ...exact }).locator("svg[aria-hidden=true]").waitFor();
  await member.unroute("**/api/instance/icon?*");
  await member.reload();
  await member.locator("#instance-icon").evaluate(icon => icon.decode());
  const invalidIcon = await operator.request.put(origin + "/api/instance/icon", {
    headers: { Origin: origin, "Content-Type": "image/png" },
    data: Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1Pe", "base64").subarray(0, 24),
  });
  assert.equal(invalidIcon.status(), 400);
  await api(operator, origin, "/api/instance/icon", "GET");
  await api(member, origin, "/api/instance/icon", "DELETE", undefined, 403);
  await button(operator, "Remove icon").click();
  await operator.getByText("Icon removed.", exact).waitFor();
  await api(operator, origin, "/api/instance/icon", "GET", undefined, 404);
  console.log("PASS hosted profiles, member/admin controls, private browser-session revocation, key rotation, workspace name and icon without URL aliases with operator and member Chromium views.");
  console.log("PASS delegated admin can manage regular groups but cannot assign or delete a protected editor group. Role demotion retires shared OAuth audience immediately.");

  const app = "/api/apps/everyone-ledger";
  await api(operator, origin, "/api/catalog/install", "POST", { entry: "ledger", id: "everyone-ledger" });
  await api(member, origin, app + "/tools/list", "POST", {}, 404);
  await operator.goto(origin + "/apps?app=everyone-ledger&view=access");
  const everyone = operator.getByRole("checkbox", { name: "Everyone in this workspace can run tools" });
  await everyone.check();
  await button(operator, "Save workspace access").click();
  await operator.getByText("Workspace access updated.", exact).waitFor();
  await api(member, origin, app + "/tools/list", "POST", {});
  await api(member, origin, app + "/source", "GET", undefined, 404);
  await api(member, origin, app + "/everyone", "PUT", { enabled: false }, 404);

  await operator.goto(origin + "/workspace");
  await operator.getByLabel("Name", exact).fill("New member");
  await button(operator, "Create invitation").click();
  await invite.waitFor();
  const newMember = await signUp(await invite.textContent(), undefined, "Fixture Research");
  operator.once("dialog", dialog => dialog.accept());
  await button(operator, "Cancel invitation for New member").click();
  await operator.getByText("This invitation is no longer pending. The member list has been updated.", exact).waitFor();
  await button(operator, "Revoke New member").waitFor();
  await api(newMember, origin, "/api/session", "GET");
  await operator.getByLabel("Name", exact).fill("Cancelled invite");
  await button(operator, "Create invitation").click();
  await invite.waitFor();
  const cancelled = new URLSearchParams(new URL(await invite.textContent()).hash.slice(1));
  operator.once("dialog", dialog => dialog.accept());
  await button(operator, "Cancel invitation for Cancelled invite").click();
  await invite.waitFor({ state: "detached" });
  const withdrawn = operator.getByRole("listitem").filter({ hasText: "Cancelled invite" });
  await withdrawn.getByText("No active invitation", exact).waitFor();
  await api(operator, origin, "/api/enroll", "POST", {
    subject: cancelled.get("enroll"), key: cancelled.get("invite"),
  }, 401);
  assert.match(await withdrawn.innerText(), /No active invitation/);
  await button(operator, "Renew invitation for Cancelled invite").click();
  await invite.waitFor();
  const replaced = new URLSearchParams(new URL(await invite.textContent()).hash.slice(1));
  assert.equal(replaced.get("enroll"), cancelled.get("enroll"));
  assert.notEqual(replaced.get("invite"), cancelled.get("invite"));
  await button(operator, "Cancel invitation for Cancelled invite").waitFor();
  const second = await operator.context().newPage();
  await second.goto(origin + "/workspace");
  await button(second, "Renew invitation for Cancelled invite").click();
  const updated = second.locator("#invite-link").filter({ hasText: /^https:\/\// });
  await updated.waitFor();
  assert.notEqual(await updated.textContent(), await invite.textContent());
  const newRole = operator.getByLabel("Role for New member", exact);
  const savedRole = operator.locator('#member-list[aria-busy="false"]').getByLabel("Role for New member");
  await newRole.selectOption("admin");
  await savedRole.locator('option[value="admin"]:checked').waitFor({ state: "attached" });
  assert.equal(await invite.count(), 0, "A superseded invitation must disappear on directory refresh");
  await newRole.selectOption("member");
  await savedRole.locator('option[value="member"]:checked').waitFor({ state: "attached" });
  const reissue = "/api/members/" + replaced.get("enroll") + "/invite";
  const replace = second.waitForResponse(response => response.url().endsWith(reissue));
  await button(second, "Renew invitation for Cancelled invite").click();
  assert.equal((await replace).status(), 201);
  operator.once("dialog", dialog => dialog.accept());
  const staleCancel = operator.waitForResponse(response => response.url().endsWith(reissue) && response.request().method() === "DELETE");
  await button(operator, "Cancel invitation for Cancelled invite").click();
  assert.equal((await staleCancel).status(), 409, "Cancelling a stale invitation cannot withdraw its replacement");
  await operator.getByText("This invitation was replaced. The newer link is unchanged.", exact).waitFor();
  await button(operator, "Cancel invitation for Cancelled invite").waitFor();
  await overlappingDirectoryReads(operator, "Cancelled invite", newRole);
  await savedRole.locator('option[value="admin"]:checked').waitFor({ state: "attached" });
  await invite.waitFor();
  await newRole.selectOption("member");
  await savedRole.locator('option[value="member"]:checked').waitFor({ state: "attached" });
  assert.equal(await invite.count(), 1, "The current link remains available through overlapping refreshes");
  await operator.route("**" + reissue, async route => {
    const first = await route.fetch();
    const revision = (await first.json()).revision;
    const newer = await second.request.post(origin + reissue, { headers: { origin, "If-Match": '"' + revision + '"' } });
    assert.equal(newer.status(), 201);
    await route.fulfill({ response: first });
  }, { times: 1 });
  await button(operator, "Renew invitation for Cancelled invite").click();
  await operator.getByText("This invitation has changed. Renew it to get a new link.", exact).waitFor();
  assert.equal(await invite.count(), 0, "A superseded invitation must never appear after a delayed response");
  await button(operator, "Renew invitation for Cancelled invite").click();
  await invite.waitFor();
  await operator.route("**/api/groups", route => route.fulfill({ status: 500 }), { times: 1 });
  operator.once("dialog", dialog => dialog.accept());
  const cancelledLink = operator.waitForResponse(response => response.url().endsWith(reissue) && response.request().method() === "DELETE");
  await button(operator, "Cancel invitation for Cancelled invite").click();
  assert.equal((await cancelledLink).status(), 204);
  await invite.waitFor({ state: "detached" });
  await second.close();
  console.log("PASS cancelling an invitation blocks enrollment and cannot revoke a member who already joined");
  await api(newMember, origin, app + "/tools/list", "POST", {});
  await api(newMember, origin, app + "/source", "GET", undefined, 404);
  await operator.goto(origin + "/apps?app=everyone-ledger&view=access");
  await everyone.uncheck();
  await button(operator, "Save workspace access").click();
  await operator.getByText("Workspace access updated.", exact).waitFor();
  await api(member, origin, app + "/tools/list", "POST", {}, 404);
  await api(newMember, origin, app + "/tools/list", "POST", {}, 404);
  console.log("PASS Everyone grants present and newly enrolled members run-only access, which the app owner can withdraw from both live sessions.");
}

async function overlappingDirectoryReads(page, label, role) {
  await page.evaluate(() => {
    const fetch = window.fetch;
    window.reads = [];
    window.fetch = async (...args) => {
      const response = await fetch(...args);
      if (new URL(response.url).pathname === "/api/members") {
        await new Promise(resolve => window.reads.push(resolve));
      }
      return response;
    };
    window.finishReads = () => {
      window.fetch = fetch;
      window.reads[1]();
      delete window.reads;
      delete window.finishReads;
    };
  });
  await button(page, "Renew invitation for " + label).click();
  await page.waitForFunction(() => window.reads.length === 1);
  const renewals = page.getByRole("button", { name: /^Renew invitation for / });
  assert.ok(await renewals.count() > 1);
  for (const renewal of await renewals.all()) assert.ok(await renewal.isDisabled(), "One invitation can use the copy field at a time");
  assert.ok(await button(page, "Create invitation").isDisabled());
  await role.selectOption("admin");
  await page.waitForFunction(() => window.reads.length === 2);
  await page.evaluate(() => window.reads[0]());
  await page.evaluate(() => window.finishReads());
}
