import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const scratch = await realpath(await mkdtemp("/tmp/runtap-git-"));
const profile = join(scratch, "owner's $HOME");
const checkout = join(scratch, "checkout");
await mkdir(checkout);
const env = { ...process.env, HOME: scratch, RUNTAP_VAULT_KEY_FILE: undefined, RUNTAP_PROFILE: undefined, RUNTAP_HOST: undefined };
const daemon = spawn(binary, ["--profile", profile, "serve"], { env,
  stdio: ["ignore", "pipe", "inherit"],
});
const exited = once(daemon, "exit");
const output = createInterface({ input: daemon.stdout });
let browser;

function run(program, args, expected = 0, cwd, environment = env) {
  const result = spawnSync(program, args, { cwd, env: environment, encoding: "utf8", timeout: 20_000 });
  assert.ifError(result.error);
  assert.equal(result.status, expected, result.stderr);
  return result;
}
const deploy = (cwd, status = 0) => run(binary, ["--profile", profile, "deploy", "release"], status, cwd);
const git = (...args) => run("git", ["-C", checkout, ...args]).stdout.trim();
const cli = (...args) => JSON.parse(run(binary, ["--profile", profile, "app", ...args]).stdout);
const failure = (...args) => run(binary, ["--profile", profile, "app", ...args], 1).stderr;

function code(version) {
  const scope = version === 1 ? "" : `publicOrigins: ["https://api.github.com"],`;
  return `import { defineApp } from "@runtap/sdk";
export default defineApp({
  name: "Git fixture",
  ${scope}
  tools: {
    read: {
      input: {type:"object",properties:{},additionalProperties:false},
      run() { return { version: ${version} }; },
    },
  },
});`;
}

async function commit(version) {
  await writeFile(join(checkout, "app.ts"), code(version));
  git("add", "app.ts");
  git("-c", "user.name=Runtap Fixture", "-c", "user.email=fixture@example.invalid",
    "-c", "commit.gpgsign=false", "commit", "-m", `App version ${version}`);
  return git("rev-parse", "HEAD");
}

try {
  const lines = output[Symbol.asyncIterator]();
  const address = (await lines.next()).value;
  const pairing = (await lines.next()).value;
  assert.match(address, /^Ready http:\/\/127\.0\.0\.1:/);
  assert.match(pairing, /^Pair http:\/\/127\.0\.0\.1:/);
  git("init", "--quiet");
  const initialCommit = await commit(1);
  cli("create", "release");
  const first = JSON.parse(deploy(checkout).stdout);
  assert.equal(first.git_commit, initialCommit);
  assert.deepEqual(cli("call", "release", "read"), { version: 1 });
  assert.equal(cli("export", "release").git_commit, initialCommit);

  await writeFile(join(checkout, "untracked.txt"), "This must never be uploaded");
  assert.match(deploy(checkout, 1).stderr, /Commit or remove checkout changes/);
  assert.equal(cli("export", "release").git_commit, initialCommit);
  await rm(join(checkout, "untracked.txt"));

  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const context = await browser.newContext({ viewport: { width: 390, height: 844 } });
  const page = await context.newPage();
  page.setDefaultTimeout(10_000);
  const exact = { exact: true };
  const button = name => page.getByRole("button", { name, ...exact });
  const activeCommit = commit => page.locator("#app-commit").filter({ hasText: `Git commit ${commit}` });
  async function schedule() {
    const job = await page.evaluate(async () => {
      const result = await fetch("/api/apps/release/jobs", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ tool: "read", input: {}, due_at: Date.now() + 3_600_000 }),
      });
      return { status: result.status, body: await result.json() };
    });
    assert.equal(job.status, 201, JSON.stringify(job));
    return job.body.id;
  }
  await page.goto(pairing.slice(5));
  await page.getByRole("link", { name: "Apps", ...exact }).click();
  await button("release").click();
  await button("Deployments").click();
  await activeCommit(initialCommit).waitFor();
  const origin = new URL(pairing.slice(5)).origin;
  await context.grantPermissions(["clipboard-write", "clipboard-read"], { origin });
  await button("Copy deploy command").click();
  await page.getByText("Copied", exact).waitFor();
  const command = await page.evaluate(() => navigator.clipboard.readText());
  await page.getByText(command, exact).waitFor();
  const firstJob = await schedule();
  await writeFile(join(checkout,"README.md"), "Documentation only");
  git("add", "README.md");
  assert.notEqual(await commit(1), initialCommit);
  run(binary, ["start"]);
  try {
    run(binary, ["app", "create", "release"]);
    const pasted = run("/bin/sh", ["-c", command], 0, checkout, {
      ...env, PATH: dirname(binary) + ":" + env.PATH, RUNTAP_HOST: "https://remembered.invalid",
    });
    assert.deepEqual(JSON.parse(run(binary, ["app", "versions", "release"]).stdout), []);
    assert.deepEqual(JSON.parse(pasted.stdout), first);
    assert.match(pasted.stderr, /No executable changes/);
    assert.equal(command, `runtap --host local --profile '${scratch}/owner'\\''s $HOME' deploy release`);
  } finally {
    run(binary, ["stop"]);
  }
  console.log("PASS pasted local deployment leaves the same app in the default profile untouched");
  const unchanged = deploy(checkout);
  assert.match(unchanged.stderr, /No executable changes/);
  assert.deepEqual(JSON.parse(unchanged.stdout), first);
  assert.deepEqual(cli("versions","release"), [first]);
  const updateCommit = await commit(2);
  const update = () => {
    const command = deploy(checkout, 1);
    assert.match(command.stderr, /Activation review required/);
    return JSON.parse(command.stdout).review;
  };
  const preview = update();
  assert.equal(cli("export", "release").git_commit, initialCommit);
  const peer = join(scratch,"peer");
  run("git",["clone","--quiet",checkout,peer]);
  await writeFile(join(peer,"app.ts"),code(10));
  run("git",["-C",peer,"-c","user.name=Peer","-c","user.email=peer@example.invalid","-c","commit.gpgsign=false","commit","-am","Peer change"]);
  const competing = JSON.parse(deploy(peer, 1).stdout).review;
  assert.notEqual(competing.version.digest, preview.version.digest);
  assert.notEqual(competing.version.git_commit, updateCommit);
  assert.equal(cli("export","release").git_commit,initialCommit);
  assert.match(failure("approve-deploy","release",preview.token),/activation review changed/);
  const reviewed = update();
  assert.equal(reviewed.version.digest,preview.version.digest);
  assert.deepEqual(cli("call","release","read"),{version:1});
  assert.equal(preview.version.git_commit, updateCommit);
  assert.deepEqual(preview.changes.map(({ name, action }) => ({ name, action })), [
    { name: "https://api.github.com", action: "added" },
  ]);
  assert.equal(preview.affected.jobs.count, 1);
  assert.deepEqual(preview.affected.jobs.sample, [{ id: firstJob, tool: "read" }]);
  assert.deepEqual(cli("call", "release", "read"), { version: 1 });

  const draft = join(scratch, "manual.ts");
  await writeFile(draft, code(3));
  cli("stage", "release", draft, "--base", first.source_revision);
  assert.match(failure("stage", "release", draft, "--base", first.source_revision), /working source changed/);
  assert.match(failure("approve-deploy", "release", reviewed.token), /working source changed/);
  const localStage = cli("export","release");
  const next = update();
  assert.deepEqual(cli("export","release"),localStage);
  await schedule();
  assert.match(failure("approve-deploy", "release", next.token), /activation review changed/);
  const fresh = update();
  assert.equal(fresh.affected.jobs.count, 2);
  const race = await page.context().newPage();
  await race.goto(new URL("/apps?app=release", pairing.slice(5)).href);
  const started = Promise.withResolvers();
  const resume = Promise.withResolvers();
  await race.route("**/tools/read/dashboard-run", async route => {
    started.resolve(route.request().headers()["if-match"]);
    await resume.promise;
    await route.continue();
  });
  const reply = race.waitForResponse(r => r.url().endsWith("/tools/read/dashboard-run"));
  await race.getByRole("button",{name:"Run tool",exact:true}).click();
  assert.equal(await started.promise, '"'+first.digest+'"');
  assert.deepEqual(cli("approve-deploy", "release", fresh.token), fresh.version);
  resume.resolve();
  assert.equal((await reply).status(),409);
  await race.getByText("The active build changed. Reload this app.",exact).waitFor();
  assert.equal(await race.locator("#tool-result").textContent(),"");
  await race.close();
  assert.match(failure("approve-deploy", "release", fresh.token), /activation review changed/);
  assert.deepEqual(cli("call", "release", "read"), { version: 2 });

  assert.equal(cli("export","release").git_commit, updateCommit);
  assert.match(failure("publish", "release", localStage.revision), /working source changed/);
  assert.equal(await readFile(draft, "utf8"), code(3));
  await page.reload();
  await page.getByRole("heading", { name: "Git fixture", ...exact }).waitFor();
  await button("Deployments").click();
  await activeCommit(updateCommit).waitFor();
  const draftText = "// Unsaved edit that must survive activation";
  await writeFile(join(checkout, "app.ts"), draftText);
  await schedule();
  await page.getByLabel("Retained build", exact).selectOption(first.digest);
  await button("Activate build").click();
  await page.getByRole("heading", { name: "Review activation", ...exact }).waitFor();
  await page.getByText("HTTPS origin https://api.github.com removed", exact).waitFor();
  await page.getByText("Scheduled runs and workflow steps affected (1)", exact).waitFor();
  await page.getByText("Scheduled runs and workflow steps resuming (2)", exact).waitFor();
  assert.deepEqual(cli("call", "release", "read"), { version: 2 });
  await button("Confirm activation").click();
  await page.getByText("Build activated.", exact).waitFor();
  await activeCommit(initialCommit).waitFor();
  assert.equal(await readFile(join(checkout, "app.ts"), "utf8"), draftText);
  assert.deepEqual(cli("call", "release", "read"), { version: 1 });
  const thirdCommit = await commit(3);
  const snapshot = run(binary, ["app", "snapshot-git", checkout]).stdout;
  assert.equal(JSON.parse(snapshot).git_commit, thirdCommit);
  await page.getByText("App tokens", exact).click();
  await page.getByLabel("Use token for", exact).selectOption("stage");
  await page.getByLabel("Token name", exact).fill("Build staging");
  await button("Create token").click();
  const token = await page.locator("#deploy-token-value").inputValue();
  assert.match(token, /^rtd_[a-f0-9]{64}$/);
  const headers = { authorization: `Bearer ${token}` };
  const sourceUrl = origin + "/api/deploy/release/source";
  cli("create", "other");
  assert.equal((await page.request.get(origin + "/api/deploy/other/source", {headers})).status(), 401);
  const {revision} = await (await page.request.get(sourceUrl, {headers})).json();
  const stage = data => page.request.put(sourceUrl, {headers, data});
  const files = JSON.parse(snapshot).files;
  const upload = await stage({...JSON.parse(snapshot),revision});
  assert.equal(upload.status(), 200, await upload.text());
  const staged = await upload.json();
  assert.equal((await stage({revision,files})).status(), 409);
  assert.equal((await page.request.post(origin + "/api/deploy/release/deploy", {headers,data:staged})).status(), 401);
  assert.deepEqual(cli("call", "release", "read"), { version: 1 });
  assert.equal(cli("export","release").git_commit, thirdCommit);
  await page.reload();
  await button("Deploy revision").click();
  await page.getByRole("heading", { name: "Review activation", ...exact }).waitFor();
  await page.locator("#candidate-version").filter({ hasText: thirdCommit }).waitFor();
  const provenance = page.locator("#candidate-version");
  const fullCommit = provenance.getByText(thirdCommit, exact);
  assert.equal(await fullCommit.isVisible(), false);
  await provenance.locator("summary").filter({ hasText: "Commit from uploader" }).click();
  await fullCommit.waitFor();
  await provenance.getByRole("button", { name: "Copy Commit from uploader", ...exact }).waitFor();
  await button("Confirm activation").click();
  await activeCommit(thirdCommit).waitFor();
  assert.deepEqual(cli("call", "release", "read"), { version: 3 });
  const gitJob = await schedule();
  const versionsBeforeNoop = cli("versions", "release");
  const third = versionsBeforeNoop.find(version => version.git_commit === thirdCommit);
  await writeFile(join(checkout, "CI.md"), "Documentation-only deployment from CI");
  git("add", "CI.md");
  assert.notEqual(await commit(3), thirdCommit);
  const docs = JSON.parse(run(binary, ["app", "snapshot-git", checkout]).stdout);
  const docsUpload = await stage({ ...docs, revision: staged.revision });
  assert.equal(docsUpload.status(), 200, await docsUpload.text());
  await page.reload();
  const stagedDeploy = page.waitForResponse(response =>
    response.request().method() === "POST" && response.url().endsWith("/api/apps/release/deploy")
  );
  await button("Deploy revision").click();
  const stagedResult = await stagedDeploy;
  assert.equal(stagedResult.status(), 200, await stagedResult.text());
  assert.deepEqual(await stagedResult.json(), third);
  await page.getByText("App deployed.", exact).waitFor();
  await activeCommit(thirdCommit).waitFor();
  assert.deepEqual(cli("versions", "release"), versionsBeforeNoop);
  assert.equal(cli("export", "release").git_commit, thirdCommit);

  await page.getByText("App tokens", exact).click();
  await page.getByLabel("Use token for", exact).selectOption("deploy");
  await page.getByLabel("Token name", exact).fill("CI deployment");
  await button("Create token").click();
  const ciToken = await page.locator("#deploy-token-value").inputValue();
  await writeFile(join(checkout, "guide with spaces.md"), "Git-owned app source\n");
  git("add", "guide with spaces.md");
  const pushed = await commit(4);
  const nextPackage = JSON.parse(run(binary, ["app", "snapshot-git", checkout]).stdout);
  const invalid = {...nextPackage, revision:staged.revision, files:[...nextPackage.files,{path:"../outside",base64:""}]};
  assert.ok([400,422].includes((await stage(invalid)).status()));
  assert.equal(cli("export","release").git_commit, thirdCommit);
  const upload4 = await stage({...nextPackage,revision:staged.revision});
  assert.equal(upload4.status(),200, await upload4.text());
  const exported = cli("export","release");
  assert.equal(exported.git_commit, pushed);
  assert.equal(Buffer.from(exported.files.find(f=>f.path==="guide with spaces.md").base64,"base64").toString(),"Git-owned app source\n");
  await symlink("app.ts", join(checkout, "indirect.ts"));
  git("add", "indirect.ts");
  await commit(5);
  assert.match(deploy(checkout, 1).stderr, /symlinks or submodules/);
  assert.deepEqual(cli("export","release"), exported);
  await page.reload();
  await button("Deploy revision").click();
  await page.getByText("Scheduled runs and workflow steps affected (1)", exact).waitFor();
  await page.getByText(new RegExp(gitJob)).waitFor();
  const previewOnly = await page.request.post(origin + "/api/deploy/release/deploy", {
    headers: { authorization: `Bearer ${ciToken}` },
    data: nextPackage,
  });
  assert.equal(previewOnly.status(), 202, await previewOnly.text());
  const ciReview = (await previewOnly.json()).review;
  assert.equal(ciReview.version.git_commit, pushed);
  assert.ok(!("token" in ciReview));
  const versionsBeforeCiNoop = cli("versions", "release");
  const ciNoop = await page.request.post(origin + "/api/deploy/release/deploy", {
    headers: { authorization: `Bearer ${ciToken}` },
    data: docs,
  });
  assert.equal(ciNoop.status(), 200, await ciNoop.text());
  assert.equal(ciNoop.headers()["runtap-deployment"], "unchanged");
  assert.deepEqual(await ciNoop.json(), third);
  assert.deepEqual(cli("versions", "release"), versionsBeforeCiNoop);
  assert.deepEqual(cli("export", "release"), exported);
  assert.deepEqual(cli("call", "release", "read"), { version: 3 });
  await button("Confirm activation").click();
  await activeCommit(pushed).waitFor();
  console.log("PASS staged and direct CI documentation-only commits kept active provenance, scheduled work, and the pending review");
  assert.deepEqual(cli("call", "release", "read"), { version: 4 });
  await page.getByText("App tokens", exact).click();
  const db = new DatabaseSync(join(profile, "apps/release.sqlite3"));
  db.exec("BEGIN IMMEDIATE");
  const pending = stage({revision: exported.revision, files});
  try {
    assert.equal(await Promise.race([pending, delay(150, "blocked")]), "blocked");
    await page.getByRole("listitem").filter({ hasText: "Build staging" }).getByRole("button", { name: "Revoke token", exact }).click();
    await page.getByText(/Build staging/).waitFor({ state: "detached", timeout: 2000 });
  } finally {
    db.exec("ROLLBACK");
    db.close();
  }
  assert.equal((await pending).status(), 404);
  console.log("PASS revocation completed while upload waited for the app database and prevented publication");
  assert.equal((await page.request.get(sourceUrl, {headers})).status(),401);
  assert.equal((await stage({...nextPackage,revision:exported.revision})).status(),401);
  assert.deepEqual(cli("export","release"), exported);
  git("rm", "indirect.ts");
  await mkdir(join(checkout, "page-assets"));
  const appPage = await context.newPage();
  let active = pushed;
  for (const [title, color] of [["First", "red"], ["Revised", "red"], ["Revised", "blue"]]) {
    await writeFile(join(checkout, "page.html"), '<link rel="stylesheet" href="assets/main.css"><h1>' + title + '</h1>');
    await writeFile(join(checkout, "page-assets/main.css"), "h1{color:" + color + "}");
    git("add", "page.html", "page-assets/main.css");
    const sha = await commit(4);
    const build = JSON.parse(deploy(checkout).stdout);
    assert.notEqual(build.git_commit, active);
    assert.equal(build.git_commit, sha);
    active = sha;
    await appPage.goto(origin + "/apps/release/page");
    const heading = appPage.frameLocator("iframe").getByRole("heading", { name: title, exact: true });
    await heading.waitFor({ timeout: 10000 });
    assert.equal(await heading.evaluate(el => getComputedStyle(el).color), color === "red" ? "rgb(255, 0, 0)" : "rgb(0, 0, 255)");
  }
  console.log("PASS page-only and CSS-only commits rendered in the isolated page");
  console.log("PASS local checkout, clean commits, staged CI, review, rollback and replay. Rejected dirty checkout, symlink, invalid path, stale writes, cross-app, deploy and revoked access.");
} finally {
  await browser?.close();
  daemon.kill();
  await exited;
  await rm(scratch, { force: true, recursive: true });
}
