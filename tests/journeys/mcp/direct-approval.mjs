import assert from "node:assert/strict";
import {spawn} from "node:child_process";
import {once} from "node:events";
import {mkdtemp,readFile,rm} from "node:fs/promises";
import {tmpdir} from "node:os";
import {join,resolve} from "node:path";
import {createInterface} from "node:readline";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { chromium } from "playwright";

const binary = resolve(process.argv[2]);
const browser = await chromium.launch({executablePath:process.env.RUNTAP_BROWSER_EXECUTABLE});
const deadline = () => ({ signal: AbortSignal.timeout(10000) });
const fixture = { negative: { message: "policy denied note", amount: -1 }, declined: {
  message: "person declined note", amount: 25,
}, low: { message: "low risk note", amount: 5 }, approved: { message: "reviewed note", amount: 30 } };
const json = raw => raw.structuredContent ?? JSON.parse(raw.content[0].text);
const client = () => new Client({ name: "Direct approval fixture", version: "1.0.0" });
const diagnostic = error => ({ message: error.message, code: error.code, data: error.data });
const report = (product, stage, receipt) => console.log(JSON.stringify({ product, stage, receipt }));

async function waitFor(operation, predicate) {
  const end = Date.now() + 15000;
  let result;
  do {
    result = await operation();
    if (predicate(result)) return result;
    await sleep(100);
  } while (Date.now() < end);
  throw new Error("Result did not settle: " + JSON.stringify(result));
}

function session(origin) {
  const cookies = new Map();
  return {
    cookies: () => [...cookies].map(([name, value]) => ({ name, value, url: origin })),
    async api(path, method, data) {
      const response = await fetch(origin + path, {
        method, headers: {
          Origin: origin,
          Cookie: [...cookies].map(entry => entry.join("=")).join("; "),
          ...(data !== undefined && { "Content-Type": "application/json" }),
        },
        body: data === undefined ? undefined : JSON.stringify(data),
        signal: AbortSignal.timeout(90000),
      });
      for (const header of response.headers.getSetCookie()) {
        const [name, value] = header.split(";")[0].split(/=(.*)/s);
        cookies.set(name, value);
      }
      const body = await response.text();
      return { status: response.status, body: body && response.headers.get("content-type")?.includes("json")
        ? JSON.parse(body) : body };
    },
  };
}

function ok(response, ...statuses) {
  assert.ok(statuses.includes(response.status), JSON.stringify(response));
  return response.body;
}

function safe(raw) {
  return JSON.parse(JSON.stringify(raw, (key, value) =>
    /^(requestId|approval_id|approval_url|approvalUrl)$/.test(key) ? "<redacted>" : value));
}

function sqliteRows(profile) {
  const db = new DatabaseSync(join(profile,"apps/ledger.sqlite3"), {readOnly: true});
  try {
    return db.prepare("SELECT message, amount FROM notes ORDER BY rowid").all().map(row=>({...row}));
  } finally { db.close(); }
}

async function setupRuntap() {
  const profile = await mkdtemp(join(tmpdir(), "runtap-direct-approval-"));
  const context = await browser.newContext();
  const page = await context.newPage();
  let daemon, origin, auth, mcp, grant, stale;
  const stderr = [];
  const stop = async () => {
    await mcp?.close().catch(() => {});
    if (daemon?.exitCode === null) {
      const ended = once(daemon, "exit", deadline());
      daemon.kill("SIGTERM");
      await ended;
    }
  };
  async function start() {
    daemon = spawn(binary, ["--profile", profile, "serve"], { stdio: ["ignore", "pipe", "pipe"] });
    daemon.stderr.on("data", chunk => stderr.push(String(chunk)));
    const reader = createInterface({ input: daemon.stdout });
    let pair;
    const timeout = setTimeout(() => reader.close(), 15000);
    try {
      for await (const line of reader) {
        if (line.startsWith("Pair ")) { pair = new URL(line.slice(5)); break; }
      }
    } finally { clearTimeout(timeout); }
    assert.ok(pair, "Runtap did not start: " + stderr.join(""));
    origin = pair.origin;
    auth = session(origin);
    ok(await auth.api("/api/pair", "POST", { token: pair.hash.slice(6) }), 204);
    await context.addCookies(auth.cookies());
  }
  async function connect() {
    mcp = client();
    await mcp.connect(new StdioClientTransport({
      command: binary, args: ["--profile", profile, "stdio"], env: { RUNTAP_MCP_STDIO_TOKEN: grant.token },
    }));
    const tools = (await mcp.listTools()).tools.map(tool => tool.name);
    assert.ok(tools.includes("ledger.record") && tools.includes("ledger.list"));
  }
  try {
    await start();
    ok(await auth.api("/api/apps", "POST", { id: "ledger" }), 201);
    const ledger = await readFile(new URL("../../../src/mcp/fixtures/ledger.ts", import.meta.url), "utf8");
    const source = ledger.replace("message TEXT NOT NULL)", "message TEXT NOT NULL, amount INTEGER NOT NULL)")
      .replace("properties: { message: { type: \"string\" } }", 'properties: { message: { type: "string" }, amount: { type: "integer" } }')
      .replace('required: ["message"]', 'required: ["message", "amount"]')
      .replace("      async run(ctx, { message }) {", `      approval: async ({toolInput}) => toolInput.amount < 0 ? "denied" : toolInput.amount < 10 ? "approved" : "user-approval",
      async run(ctx, { message, amount }) {`)
      .replace("INSERT INTO notes (message) VALUES (?)\", [message]", 'INSERT INTO notes (message, amount) VALUES (?, ?) ", [message, amount]')
      .replace("return { saved: message, id: saved.lastInsertRowId };", "return { saved: message, amount, id: saved.lastInsertRowId };")
      .replace("SELECT id, message FROM notes", "SELECT id, message, amount FROM notes");
    const { revision } = ok(await auth.api("/api/apps/ledger/source", "PUT", {
      files: [{ path: "app.ts", base64: Buffer.from(source).toString("base64") }],
    }), 200);
    ok(await auth.api("/api/apps/ledger/deploy", "POST", { revision }), 200);
    grant = ok(await auth.api("/api/mcp/stdio-grants", "POST", {
      tools: ["record", "list"].map(tool => ({ app: "ledger", tool })),
    }), 201);
    await connect();
  } catch (error) {
    await stop();
    await rm(profile, { recursive: true, force: true });
    throw error;
  }
  const call = (name, args = {}) => mcp.callTool({ name, arguments: args }).then(json);
  const status = id => call("__runtap.approval", { approval_id: id });
  return {
    name: "runtap",
    write: input => call("ledger.record", input).catch(diagnostic),
    result: raw => (raw.status === "succeeded" ? raw.result : raw),
    denied(raw) {
      assert.ok(raw.data?.reason === "approval_denied" || raw.status === "denied", JSON.stringify(raw));
    },
    async rows() { return (await call("ledger.list")).notes.map(({ message, amount }) => ({ message, amount })); },
    pending(raw) {
      assert.equal(raw.status, "approval_required");
      assert.equal(raw.status_tool, "__runtap.approval");
      return raw.approval_id;
    },
    async decide(raw, input, accepts, id) {
      assert.equal(new URL(raw.approval_url).origin, origin);
      await page.goto(raw.approval_url);
      const row = page.locator("#approval-" + id);
      const review = row.getByRole("textbox", { name: "Input for ledger.record" });
      await review.waitFor();
      assert.deepEqual(JSON.parse(await review.inputValue()), input);
      if (accepts) {
        stale = await context.newPage();
        await stale.goto(raw.approval_url);
        await stale.locator("#approval-" + id).getByRole("button", { name: "Approve call" }).waitFor();
      }
      await row.getByRole("button", { name: accepts ? "Approve call" : "Deny call" }).click();
      const confirmation = accepts ? "Tool call approved." : "Tool call denied.";
      await page.getByText(confirmation, { exact: true }).waitFor();
      return confirmation;
    },
    terminal: id => waitFor(() => status(id), outcome => ["succeeded", "denied", "failed"].includes(outcome.status)),
    async replay(id, input) {
      const error = "This approval is no longer waiting for a decision. Check its status before calling the tool again.";
      await stale.locator("#approval-" + id).getByRole("button", { name: "Approve call" }).click();
      await stale.getByText(error, { exact: true }).waitFor();
      const decision = await auth.api("/api/mcp/approvals/" + id + "/approve", "POST", { input });
      assert.equal(decision.status, 409);
      assert.deepEqual(decision.body, { reason: "approval_closed", error });
      return { decisionStatus: decision.status, ...decision.body, statusReceipt: await status(id) };
    },
    async restart() {
      await stop();
      const rows = sqliteRows(profile);
      await start();
      await connect();
      return rows;
    },
    async close() { await stop(); await rm(profile, { recursive: true, force: true }); },
  };
}

async function exercise(product) {
  const log = (stage, value) => report(product.name, stage, safe(value));
  const assertResult = (receipt, input) => {
    const { saved, amount } = product.result(receipt);
    assert.deepEqual({ message: saved, amount }, input);
  };
  try {
    assert.deepEqual(await product.rows(), []);
    const refused = await product.write(fixture.negative);
    log("policy-denied", refused);
    product.denied(refused);
    assert.deepEqual(await product.rows(), []);
    const declined = await product.write(fixture.declined);
    log("person-declined-pause", declined);
    const declinedId = product.pending(declined);
    assert.deepEqual(await product.rows(), []);
    log("person-declined-browser", await product.decide(declined, fixture.declined, false, declinedId));
    const rejected = await product.terminal(declinedId);
    log("person-declined-terminal", rejected);
    product.denied(rejected);
    const afterDenial = await product.rows();
    assert.deepEqual(afterDenial, []);
    log("rows-after-denials", afterDenial);
    const low = await product.write(fixture.low);
    log("low", low);
    assertResult(low, fixture.low);
    assert.deepEqual(await product.rows(), [fixture.low]);
    const high = await product.write(fixture.approved);
    log("approved-pause", high);
    const id = product.pending(high);
    assert.deepEqual(await product.rows(), [fixture.low]);
    log("approved-browser", await product.decide(high, fixture.approved, true, id));
    const completed = await product.terminal(id);
    log("approved-terminal", completed);
    assertResult(completed, fixture.approved);
    log("replayed", await product.replay(id, fixture.approved));
    const expected = [fixture.low, fixture.approved];
    const rows = await product.rows();
    assert.deepEqual(rows, expected);
    log("rows-after-replay", rows);
    const stored = await product.restart();
    assert.deepEqual(stored, expected);
    log("physical-sqlite-rows", stored);
    const durableRows = await product.rows();
    assert.deepEqual(durableRows, expected);
    log("rows-after-restart", durableRows);
  } finally { await product.close(); }
}

try {
  await exercise(await setupRuntap());
} finally {
  await browser.close();
}
