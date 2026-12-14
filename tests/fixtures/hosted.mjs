import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { request } from "node:http";
import { createServer } from "node:https";
import { createServer as tcpServer } from "node:net";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

const { chromium } = await import(pathToFileURL(process.env.RUNTAP_BROWSER_MODULE));
export async function hosted(binary, run, { operatorLabel = "Operator", memberLabel = "Private Activity member" } = {}) {
  const scratch = await mkdtemp("/tmp/runtap-activity-");
  const profile = join(scratch, "profile");
  let daemon, server, browser, origin;

  async function session(invitation) {
    const context = await browser.newContext({ ignoreHTTPSErrors: true });
    const page = await context.newPage({ viewport: { width: 1200, height: 900 } });
    page.setDefaultTimeout(10_000);
    await page.goto(invitation);
    await page.getByRole("button", { name: "Accept invitation" }).click();
    await page.getByRole("button", { name: "Continue to sign in" }).click();
    await page.getByRole("button", { name: "Sign in", exact: true }).click();
    await page.getByText(/^Signed in as/).waitFor();
    const { subject } = await (await page.request.get(origin + "/api/session")).json();
    return { page, subject };
  }

  try {
    const key = join(scratch, "key.pem");
    const cert = join(scratch, "cert.pem");
    execFileSync(
      "openssl",
      [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-noenc",
        "-days",
        "1",
        "-subj",
        "/CN=127.0.0.1",
        "-addext",
        "subjectAltName=IP:127.0.0.1",
        "-keyout",
        key,
        "-out",
        cert,
      ],
      { stdio: "ignore" },
    );
    const candidate = tcpServer();
    candidate.listen(0, "127.0.0.1");
    await once(candidate, "listening");
    const upstream = candidate.address().port;
    await new Promise((resolve) => candidate.close(resolve));
    server = createServer({ key: await readFile(key), cert: await readFile(cert) }, (incoming, outgoing) => {
      const backend = request(
        {
          host: "127.0.0.1",
          port: upstream,
          path: incoming.url,
          method: incoming.method,
          headers: incoming.headers,
        },
        (response) => {
          outgoing.writeHead(response.statusCode, response.headers);
          response.pipe(outgoing);
        },
      );
      outgoing.on("close", () => backend.destroy());
      backend.on("error", () => outgoing.destroy());
      incoming.pipe(backend);
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    origin = `https://127.0.0.1:${server.address().port}`;
    daemon = spawn(binary, ["--profile", profile, "host", "--bind", `127.0.0.1:${upstream}`, "--origin", origin], {
      stdio: ["ignore", "pipe", "inherit"],
      env: {
        ...process.env,
        RUNTAP_TELEMETRY_EXPORT: "0",
      },
    });
    const lines = createInterface({ input: daemon.stdout });
    const [ready] = await once(lines, "line", { signal: AbortSignal.timeout(25_000) });
    assert.equal(ready, "Ready " + origin);
    lines.close();

    browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
    const operatorInvite = execFileSync(binary, ["--profile", profile, "operator-invite", "--label", operatorLabel], { encoding: "utf8" }).trim();
    const { page: operator, subject: operatorId } = await session(operatorInvite);
    await operator.getByRole("link", { name: "Workspace", exact: true }).click();
    await operator.getByLabel("Name", { exact: true }).fill(memberLabel);
    await operator.getByRole("button", { name: "Create invitation" }).click();
    const invitation = operator.locator("#invite-link").filter({ hasText: /^https:\/\// });
    await invitation.waitFor();
    const { page: member, subject: memberId } = await session(await invitation.textContent());
    assert.notEqual(memberId, operatorId);
    await run({ member, operator, memberId, operatorId, profile, origin, browser, daemon });
  } finally {
    await browser?.close();
    if (daemon?.exitCode === null && daemon.signalCode === null) {
      const ended = once(daemon, "exit");
      daemon.kill();
      await ended;
    }
    server?.closeAllConnections();
    if (server) await new Promise((resolve) => server.close(resolve));
    await rm(scratch, { recursive: true, force: true });
  }
}
