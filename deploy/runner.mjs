import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import pins from "./runner.json" with { type: "json" };

const [target, output] = process.argv.slice(2);
const assets = pins[target];
if (!assets || !output) throw new Error("Specify a target from deploy/runner.json and an output directory");

function verify(bytes, digest, what) {
  if (createHash("sha256").update(bytes).digest("hex") !== digest) {
    throw new Error(what + " does not match deploy/runner.json");
  }
}

async function download(url) {
  const local = process.env.RUNTAP_ARCHIVE_DIR;
  if (local) return readFileSync(join(local, basename(url)));
  const response = await fetch(url, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) throw new Error(url + " returned " + response.status);
  return Buffer.from(await response.arrayBuffer());
}

mkdirSync(output);
for (const name of ["esbuild", "workerd"]) {
  const pin = assets[name];
  const input = await download(pin.url);
  verify(input, pin.archive, name + " archive");
  const file = "package/bin/" + name;
  const entry = execFileSync("tar", ["-tvzf", "-", file], { input, encoding: "utf8" });
  if (!entry.startsWith("-")) throw new Error(file + " is not a regular file");
  const bytes = execFileSync("tar", ["-xOzf", "-", file], { input, maxBuffer: 192 * 1024 * 1024 });
  verify(bytes, pin.sha256, name + " executable");
  writeFileSync(join(output, name), bytes, { mode: 0o555, flag: "wx" });
}
