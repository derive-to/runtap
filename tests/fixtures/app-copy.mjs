import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { copyFile, readFile, link, mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const scratch = await mkdtemp("/tmp/runtap-copy-");
const profile = join(scratch, "profile");
let daemon, browser;

async function start() {
  daemon = spawn(binary, ["--profile", profile, "serve"], { env: { ...process.env, HOME: scratch, RUNTAP_VAULT_KEY_FILE: undefined },
    stdio: ["ignore", "pipe", "inherit"],
  });
  const output = createInterface({ input: daemon.stdout });
  const lines = output[Symbol.asyncIterator]();
  const address = (await lines.next()).value;
  const pairing = (await lines.next()).value;
  assert.match(address, /^Ready http:\/\/127\.0\.0\.1:/);
  assert.match(pairing, /^Pair http:\/\/127\.0\.0\.1:/);
  output.close();
  return pairing.slice(5);
}

async function stop() {
  if (daemon?.exitCode === null && daemon.signalCode === null) {
    const exited = once(daemon, "exit");
    daemon.kill();
    await exited;
  }
}

function command(args, status = 0) {
  const result = spawnSync(binary, ["--profile", profile, "app", ...args], {
    encoding: "utf8", timeout: 20_000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, status, result.stderr);
  return result;
}

const cli = (...args) => JSON.parse(command(args).stdout);
const record = (app, message) => cli("call", app, "record", "--input", JSON.stringify({ message }));
const notes = app => cli("call", app, "list").notes.map(note => note.message);

try {
  const pairing = await start();
  cli("install", "ledger", "notes");
  const deployed = cli("export", "notes");
  const [version] = cli("versions", "notes");
  record("notes", "Original entry");
  const draftFile = join(scratch, "app.ts");
  await writeFile(draftFile, "export default null;\n");
  cli("stage", "notes", draftFile, "--base", deployed.revision);
  const working = cli("export", "notes");
  assert.notEqual(working.revision, deployed.revision);

  const copy = cli("copy", "notes", "notes-clone");
  assert.deepEqual(copy.copied_from, { app: "notes", source_revision: deployed.revision });
  assert.deepEqual(copy.active, version);
  assert.deepEqual(cli("export", "notes-clone"), deployed);
  assert.deepEqual(cli("versions", "notes-clone"), [version]);
  assert.deepEqual(cli("export", "notes"), working);
  assert.deepEqual(notes("notes-clone"), []);
  record("notes-clone", "Copied app entry");
  assert.deepEqual(notes("notes"), ["Original entry"]);
  assert.match(command(["copy", "notes", "notes-clone"], 1).stderr, /That app already exists/);
  assert.deepEqual(notes("notes-clone"), ["Copied app entry"]);
  const apps = join(profile, "apps");
  const scratchPrefix = ".runtap-stage-";
  const staleWal = join(apps, "retry.sqlite3-wal");
  await writeFile(staleWal, "stale sidecar");
  assert.match(command(["copy", "notes", "retry"], 1).stderr, /That app already exists/);
  await rm(staleWal);
  assert.equal(cli("copy", "notes", "retry").id, "retry");
  assert.ok(!(await readdir(apps)).some(name => name.startsWith(scratchPrefix)));

  const ledgerSource = Buffer.from(deployed.files.find(file => file.path === "app.ts").base64, "base64").toString();
  const migration = "CREATE TABLE existing_note (id INTEGER NOT NULL); INSERT INTO existing_note VALUES ((SELECT id FROM notes LIMIT 1));";
  const upgrade = ledgerSource.replace("\n  ],\n  tools:", `\n    ${JSON.stringify(migration)},\n  ],\n  tools:`);
  assert.notEqual(upgrade, ledgerSource);
  const upgradeFile = join(scratch, "upgrade.ts");
  await writeFile(upgradeFile, upgrade);
  const staged = cli("stage", "notes", upgradeFile, "--base", working.revision);
  const activation = command(["publish", "notes", staged.revision], 1);
  assert.match(activation.stderr, /Activation review required/);
  const { review } = JSON.parse(activation.stdout);
  const upgraded = cli("approve-deploy", "notes", review.token);
  const upgradedCopy = cli("copy", "notes", "upgraded-copy");
  assert.deepEqual(upgradedCopy.active, upgraded);
  assert.deepEqual(notes("upgraded-copy"), []);

  cli("create", "draft");
  cli("stage", "draft", draftFile);
  const draft = cli("export", "draft");
  const binaryFile = { path: "data.bin", base64: Buffer.from([0, 255, 13, 10]).toString("base64") };
  const gitCommit = "f".repeat(40);
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  page.setDefaultTimeout(10_000);
  const exact = { exact: true };
  await page.goto(pairing);
  await page.getByRole("link", { name: "Apps", ...exact }).click();
  const origin = new URL(pairing).origin;
  const save = await page.request.put(origin + "/api/apps/draft/source", {
    headers: { Origin: origin },
    data: { ...draft, files: [...draft.files, binaryFile], git_commit: gitCommit },
  });
  assert.equal(save.status(), 200, await save.text());
  const saved = cli("export", "draft");
  assert.equal(saved.git_commit, gitCommit);
  assert.ok(saved.files.some(file => file.path === binaryFile.path && file.base64 === binaryFile.base64));
  await page.goto(origin + "/apps?app=notes");
  await page.getByRole("heading", { name: "Ledger", ...exact }).waitFor();
  await page.locator(".switcher small").filter({hasText: /^notes$/}).waitFor();
  await page.getByLabel("Switch app", exact).selectOption("notes-clone");
  await page.locator(".switcher small").filter({hasText: /^notes-clone$/}).waitFor();
  await page.locator("#tool-name").selectOption("list");
  await page.getByRole("button", { name:"Run tool", ...exact }).click();
  await page.getByText("Copied app entry", exact).first().waitFor();
  assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()).notes.map(note => note.message), ["Copied app entry"]);
  await page.getByLabel("Switch app", exact).selectOption("notes");
  await page.locator(".switcher small").filter({hasText: /^notes$/}).waitFor();
  await page.getByRole("button", { name: "Deployments", ...exact }).click();
  await page.getByRole("button", { name: "Make a copy", ...exact }).waitFor();
  await page.getByLabel("Switch app", exact).selectOption("draft");
  await page.getByRole("heading", { name: "draft", ...exact }).waitFor();
  await writeFile(draftFile, "Unsaved work");
  await page.route(origin + "/api/apps", async route => {
    const response = await route.fetch();
    await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
    await route.fulfill({ response });
  }, { times: 1 });
  await page.getByLabel("New app ID", exact).fill("draft-clone");
  await page.getByRole("button", { name: "Make a copy", ...exact }).click();
  await page.getByText("App copied.", exact).waitFor();
  assert.equal(await readFile(draftFile, "utf8"), "Unsaved work");
  assert.deepEqual(cli("export", "draft"), saved);
  await page.getByRole("heading", { name: "draft-clone", ...exact }).waitFor();
  await page.getByText("Copied from draft · Git commit " + gitCommit.slice(0, 12), exact).waitFor();
  await page.getByText("Undeployed", exact).waitFor();
  assert.deepEqual(cli("export", "draft-clone"), saved);

  const pending = join(scratch, "pending.json");
  await writeFile(pending, JSON.stringify({ ...saved, files: [] }));
  await page.getByLabel("New app ID", exact).fill("draft-with-pending-snapshot");
  await page.getByRole("button", { name: "Make a copy", ...exact }).click();
  await page.getByRole("heading", { name: "draft-with-pending-snapshot", ...exact }).waitFor();
  assert.deepEqual(JSON.parse(await readFile(pending, "utf8")), { ...saved, files: [] });
  assert.deepEqual(cli("export", "draft-with-pending-snapshot"), saved);

  const failList = route => route.request().method() === "GET" ? route.fulfill({ status: 503 }) : route.continue();
  await page.route("**/api/apps", failList);
  await page.getByLabel("New app ID", exact).fill("draft-refresh-failed");
  await page.getByRole("button", { name: "Make a copy", ...exact }).click();
  await page.getByText("App copied as draft-refresh-failed. Reload Apps to open it.", exact).waitFor();
  await page.unroute("**/api/apps", failList);
  assert.deepEqual(cli("export", "draft-refresh-failed"), saved);

  await stop();
  const interruptedStage = scratchPrefix + "interrupted";
  const unrelatedStage = scratchPrefix + "unrelated";
  for (const [app, stage] of [["interrupted", interruptedStage], ["unrelated", unrelatedStage]]) {
    await mkdir(join(apps, stage));
    await copyFile(join(apps, "notes.sqlite3"), join(apps, stage, `${app}.sqlite3`));
  }
  await link(join(apps, interruptedStage, "interrupted.sqlite3"), join(apps, "interrupted.sqlite3"));
  await copyFile(join(apps, "notes.sqlite3"), join(apps, "unrelated.sqlite3"));
  const host = new DatabaseSync(join(profile, "host.sqlite"));
  const claim = host.prepare("INSERT INTO pending_apps (app,stage) VALUES (?,?)");
  claim.run("interrupted", interruptedStage);
  claim.run("unrelated", unrelatedStage);
  host.exec("INSERT INTO apps(app,owner) SELECT 'partial', owner FROM apps WHERE app='notes'");
  host.close();
  await writeFile(join(apps, "partial.sqlite3"), "");
  await start();
  const files = await readdir(apps);
  assert.ok(!files.some(name => name.startsWith(scratchPrefix)));
  assert.ok(!files.includes("interrupted.sqlite3"));
  assert.ok(files.includes("unrelated.sqlite3"));
  assert.ok(!cli("list").some(app => app.id === "unrelated"));
  assert.match(command(["copy", "notes", "unrelated"], 1).stderr, /That app already exists/);
  assert.match(command(["create", "unrelated"], 1).stderr, /App not found/);
  const occupied = join(apps, "unrelated.sqlite3");
  const original = await readFile(occupied);
  const conflict = command(["install", "ledger", "unrelated"], 1);
  assert.equal(conflict.stdout, "");
  assert.equal(conflict.stderr.trim(), "App ID unavailable. Choose a new ID and review again.");
  assert.deepEqual(await readFile(occupied), original);
  assert.ok(!cli("list").some(app => app.id === "unrelated"));
  assert.equal(cli("copy", "notes", "interrupted").id, "interrupted");
  assert.match(command(["create", "partial"], 1).stderr, /That app already exists/);
  assert.equal((await readFile(join(apps, "partial.sqlite3"))).length, 0);
  assert.deepEqual(notes("notes-clone"), ["Copied app entry"]);
  assert.deepEqual(notes("notes"), ["Original entry"]);
  assert.deepEqual(cli("export", "draft-clone"), saved);
  console.log(`PASS Local CLI and Chromium ${browser.version()} app copy: exact active source and schema, isolated data, duplicate and stale-sidecar rejection, draft with binary/Git provenance, unsaved edits preserved, and restart recovery preserved the unrelated database and freed the interrupted ID.`);
} finally {
  await browser?.close();
  await stop();
  await rm(scratch, { force: true, recursive: true });
}
