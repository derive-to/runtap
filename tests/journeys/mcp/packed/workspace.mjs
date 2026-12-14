import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { chromium } from "playwright";

export function workspace(name, journey) {
  test(name, async () => {
    const home = mkdtempSync(join(tmpdir(), "rt-"));
    const out = join(process.env.RUNTAP_DASHBOARD_SCREENSHOTS, name);
    mkdirSync(out, { recursive: true });
    const run = (exe, ...args) =>
      execFileSync(exe, args, {
        env: { HOME: home, PATH: "/usr/bin:/bin:/usr/sbin:/sbin" },
        cwd: home,
        encoding: "utf8",
        timeout: 45_000,
        stdio: ["ignore", "pipe", "pipe"],
      });
    const cli = (...args) => run(join(home, ".local/bin/runtap"), ...args);
    let browser, started;
    try {
      const archive = process.env.RUNTAP_DISTRIBUTION;
      const digest = run("/usr/bin/shasum", "-a", "256", archive).split(" ")[0];
      assert.equal(digest, process.env.RUNTAP_DISTRIBUTION_SHA);
      console.log(digest, archive);
      run("tar", "-xzf", archive);
      const installed = run("./Runtap/install");
      started = true;
      const url = new URL(installed.match(/^Pair (http:\/\/127\.0\.0\.1:\d+\/#pair=\S+)/m)[1]);
      browser = await chromium.launch({ executablePath: process.env.RUNTAP_BROWSER_EXECUTABLE });
      const errors = [];
      const context = await browser.newContext({ viewport: { width: 1366, height: 900 } });
      const page = await context.newPage();
      page.on("pageerror", (error) => errors.push(error.message));
      page.setDefaultTimeout(7500);
      const button = (name) => page.getByRole("button", { name, exact: true });
      const api = async (path, data, method = "POST") => {
        const response = await page.request.fetch(url.origin + "/api/" + path, {
          method,
          headers: { Origin: url.origin },
          data,
        });
        assert(response.ok(), path + " returned " + response.status());
        if (response.status() !== 204) return response.json();
      };
      const instance = await api("instance", undefined, "GET");
      assert.equal(cli("--version").trim(), "runtap " + instance.version);
      const install = (...ids) => {
        const { index_digest, reviewed } = JSON.parse(cli("app", "inspect", ...ids)).install;
        cli("app", "install", ...ids, "--feed", "local", "--index-digest", index_digest, "--reviewed", reviewed);
      };
      const capture = async (label, { fullPage = false, mobileLast = false } = {}) => {
        for (const width of [1366, 390]) {
          await page.setViewportSize({ width, height: width === 1366 || mobileLast ? 900 : 844 });
          await page.waitForTimeout(280);
          if (!mobileLast) await page.evaluate(() => scrollTo(0, 0));
          assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), width, label);
          const overlaps = await page.evaluate(() =>
            [...document.querySelectorAll("label[for]")]
              .filter((label) => {
                const control = label.control;
                if (
                  !control ||
                  label.contains(control) ||
                  !control.offsetHeight ||
                  !label.offsetHeight ||
                  control.type === "checkbox"
                )
                  return false;
                const a = label.getBoundingClientRect(),
                  b = control.getBoundingClientRect();
                return a.right > b.left && b.right > a.left && b.top < a.bottom;
              })
              .map((label) => label.htmlFor),
          );
          assert.deepEqual(overlaps, [], label + ": overlapping labels");
          await page.screenshot({ path: join(out, label + "-" + width + ".png"), fullPage });
        }
        if (!mobileLast) await page.setViewportSize({ width: 1366, height: 900 });
      };
      await journey({ home, out, browser, page, button, url, api, cli, install, capture });
      assert.deepEqual(errors, []);
    } finally {
      try {
        await browser?.close();
      } finally {
        if (started) cli("stop");
        rmSync(home, { recursive: true, force: true });
      }
    }
  });
}
