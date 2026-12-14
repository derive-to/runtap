import { execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, rmSync } from "node:fs";
import { basename, join } from "node:path";

const out = process.env.OUT_DIR;
const cwd = mkdtempSync(join(out, "dashboard-"));
const npm = (...args) => execFileSync("npm", args, { cwd, stdio: "inherit" });

try {
  cpSync("web", cwd, {
    recursive: true,
    filter: path => !["dist", "node_modules"].includes(basename(path)),
  });
  npm("ci", "--include=dev", "--ignore-scripts", "--prefer-offline", "--no-audit", "--no-fund");
  npm("run", "build", "--", "--outDir", join(out, "dist"), "--emptyOutDir");
} finally {
  rmSync(cwd, { force: true, recursive: true });
}
