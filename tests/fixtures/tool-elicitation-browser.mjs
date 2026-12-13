import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { resolve } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
const binary = resolve(process.argv[2] ?? "target/debug/runtap");
const profile = await mkdtemp("/tmp/rt-input-ui-");
const source = await readFile(new URL("../../src/mcp/fixtures/tool-input.ts", import.meta.url), "base64");
let daemon, exited, browser, origin;

async function start(page) {
  daemon = spawn(binary, ["--profile", profile, "serve"], { env: { ...process.env, HOME: profile, RUNTAP_VAULT_KEY_FILE: undefined }, stdio: ["ignore", "pipe", "inherit"] });
  exited = once(daemon, "exit");
  const lines = createInterface({ input: daemon.stdout })[Symbol.asyncIterator]();
  const { value: ready } = await lines.next();
  const { value: pair } = await lines.next();
  origin = ready.split(" ")[1];
  assert.ok(pair.startsWith("Pair " + origin));
  await page.goto(pair.slice(5));
  await page.getByRole("link", { name: "Apps", exact: true }).waitFor();
}

try {
  browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
  const page = await browser.newPage();
  page.setDefaultTimeout(12_000);
  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  await start(page);
  const app = "/api/apps/form-tool";
  const request = async (method, path, data, status) => {
    const response = await page.request.fetch(origin + path, { method, data, headers: { Origin: origin } });
    assert.equal(response.status(), status, await response.text());
    if (response.headers()["content-type"]?.startsWith("application/json")) return response.json();
  };
  await request("POST", "/api/apps", { id: "form-tool" }, 201);
  const saved = await request("PUT", app + "/source", { files: [{ path: "app.ts", base64: source }] }, 200);
  await request("POST", app + "/deploy", saved, 200);
  await page.reload();
  await page.getByRole("link", { name: "Apps", exact: true }).click();
  await page.getByRole("button", { name: "form-tool", exact: true }).click();
  const tool = page.locator("#run-tool");
  const input = page.getByRole("region", { name: "Tool input request" });
  const run = async (name, label) => {
    await tool.getByLabel("Tool", { exact: true }).selectOption(name);
    await tool.getByLabel("label", { exact: true }).fill(label);
    await tool.getByRole("button", { name: "Run tool", exact: true }).click();
  };
  const readyForm = () => input.getByRole("heading", { name: "Tool needs input" }).waitFor();
  const currentForm = async () => {
    const id = await input.getAttribute("data-form-session");
    const path = "/api/mcp/forms/" + id;
    return [path, (await request("GET", path, undefined, 200)).prompt];
  };
  await run("collect", "browser");
  await readyForm();
  const [path, prompt] = await currentForm();
  assert.equal((await fetch(origin + path)).status, 401);
  await request("POST", path, { prompt_id: prompt.id, response: {
    action: "accept", content: { reason: "made-up", count: 99 },
  } }, 422);
  assert.deepEqual(await request("POST", app + "/tools/records", {}, 200), { records: ["before:browser"] });
  await input.getByLabel("reason", { exact: true }).selectOption({ label: "reviewed" });
  await input.getByLabel("count", { exact: true }).fill("2");
  await input.getByRole("button", { name: "Continue", exact: true }).click();
  await tool.getByRole("heading", { name: "Run completed", exact: true }).waitFor();
  assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { action: "accept", reason: "reviewed", count: 2 });
  await request("POST", path, { prompt_id: prompt.id, response: { action: "cancel" } }, 404);

  await run("gated", "approved");
  await tool.getByRole("heading", { name: "Review tool request" }).waitFor();
  await tool.getByRole("button", { name: "Approve and run" }).click();
  await readyForm();
  const count = input.getByLabel("count", { exact: true });
  await count.fill("2");
  const sessionId = await input.getAttribute("data-form-session");
  await page.route(origin + "/api/mcp/approvals/" + sessionId, route => route.fulfill({ status: 503 }), { times: 1 });
  const retry = page.getByRole("button", { name: "Check run status" });
  await retry.waitFor();
  assert.equal(await count.inputValue(), "2");
  assert.ok(await count.evaluate(el => document.activeElement === el));
  for (const name of ["Continue", "Decline input", "Cancel input"]) {
    assert.ok(await input.getByRole("button", { name, exact: true }).isDisabled());
  }
  await retry.click();
  assert.equal(await count.inputValue(), "2");
  await input.getByRole("button", { name: "Decline input" }).click();
  await tool.getByRole("heading", { name: "Run completed", exact: true }).waitFor();
  assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), { action: "decline" });

  const records = ["before:browser", "after:browser:reviewed", "before:approved"];
  for (const [label, signal] of [["restart", "SIGKILL"], ["shutdown", "SIGTERM"]]) {
    await run("collect", label);
    await readyForm();
    const [stale, abandoned] = await currentForm();
    const before = performance.now();
    const guard = setTimeout(() => daemon.kill("SIGKILL"), 25_000);
    daemon.kill(signal);
    const [code, reason] = await exited;
    clearTimeout(guard);
    if (signal === "SIGTERM") {
      assert.equal(reason, null, "SIGTERM exceeded the container grace period");
      assert.equal(code, 0);
    }
    console.log(signal, "with an unanswered prompt stopped in", Math.round(performance.now()-before), "ms");
    await start(page);
    await request("POST", stale, { prompt_id: abandoned.id, response: { action: "cancel" } }, 404);
    records.push("before:" + label);
    assert.deepEqual(await request("POST", app + "/tools/records", {}, 200), { records });
    if (signal === "SIGKILL") {
      await page.getByRole("link", { name: "Apps", exact: true }).click();
      await page.getByRole("button", { name: "form-tool", exact: true }).click();
    }
  }
  const interactive = `
    import {defineApp} from "@runtap/sdk";
    const input = {type:"object"};
    const ask = ctx => ctx.elicit({mode:"form",message:"Save the summary?", requestedSchema:{
      type:"object", properties:{summary:{type:"string"}}, required:["summary"]
    }});
    export default defineApp({
      events:{saved:{payload:input}},
      migrations:["CREATE TABLE notes (text TEXT NOT NULL)"],
      tools:{
        prepare:{input,async run(ctx) {
          const answer=await ask(ctx);
          if(answer.action!=="accept")return answer;
          await ctx.sql.execute("INSERT INTO notes VALUES (?)",[answer.content.summary]);
          await ctx.emit("saved",answer.content);
          const again=await ask(ctx).catch(error=>error.reason);
          return {again,rows:await ctx.sql.query("SELECT text FROM notes ORDER BY rowid")};
        }},
        other:{input,run:({sql})=>sql.execute("INSERT INTO notes VALUES ('concurrent')")}
      }
    });
  `;
  const notes = "/api/apps/notes";
  await request("POST", "/api/apps", { id: "notes" }, 201);
  const candidate = await request("PUT", notes + "/source", {
    files: [{ path: "app.ts", base64: Buffer.from(interactive).toString("base64") }],
  }, 200);
  await request("POST", notes + "/deploy", candidate, 200);
  await page.goto(origin + "/apps?app=notes&tool=prepare");
  await tool.getByLabel("Tool", {exact:true}).selectOption("prepare");
  await tool.getByRole("button", { name: "Run tool", exact: true }).click();
  await readyForm();
  await request("POST", notes + "/tools/other", {}, 200);
  await input.getByLabel("summary", {exact:true}).fill("approved");
  await input.getByRole("button", {name:"Continue",exact:true}).click();
  await tool.getByRole("heading", {name:"Run completed",exact:true}).waitFor();
  assert.deepEqual(JSON.parse(await page.locator("#tool-result").textContent()), {
    again:"unavailable", rows:[{text:"concurrent"},{text:"approved"}],
  });
  console.log("PASS event app asks before SQL, a parallel write finishes, and no prompt can hold the transaction");
  assert.deepEqual(errors, []);
  console.log("PASS Chromium answered live tool forms and browser-approved calls, rejected replay, and did not restart or repeat an interrupted invocation");
} finally {
  await browser?.close();
  if (daemon?.exitCode === null) {
    daemon.kill("SIGTERM");
    await exited;
  }
  await rm(profile, { recursive: true, force: true });
}
