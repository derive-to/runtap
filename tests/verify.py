#!/usr/bin/env python3
"""Build a clean macOS release and run its acceptance checks."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "deploy"))
from release import ROOT, clean_revision, sha256, stage_catalog, version, write_archive

MCP = Path("tests/journeys/mcp")
FIXTURES = Path("tests/fixtures")
CARGO = ["cargo", "test", "--locked"]
LANES = [
    ["source", "unit", "runner-extra", "project-cli", "clippy", "sdk", "sdk-types", "version", "jobs", "runner", "updates"],
    ["approvals", "workspace-restart", "forms", "groups", "diagnostics", "installed", "hosted-navigation"],
    ["remote", "providers", "sso", "telemetry", "signals", "mcp"],
    ["catalog", "lifecycle", "git", "release", "cli", "connection", "first-run"],
    ["portfolio"],
    ["tool-forms", "managed-webhook-browser", "local-members", "app-copy", "authored-workflow-browser"],
]
FIRST = ["programs", "approval-entrypoints", "tool-input"]
CHECKS = FIRST + [name for lane in LANES for name in lane]


def logged(log, command, env, cwd="."):
    print("+", *command, file=log, flush=True)
    subprocess.run(command, cwd=cwd, env=env, stdout=log, stderr=subprocess.STDOUT, check=True)


def prepare(out, catalog, revision):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("RUNTAP_", "OTEL_"))}
    for key in ("PYTHONOPTIMIZE", "NODE_OPTIONS", "NODE_TEST_CONTEXT", "NODE"):
        env.pop(key, None)
    if cache := os.environ.get("RUNTAP_ARCHIVE_DIR"):
        env["RUNTAP_ARCHIVE_DIR"] = str((ROOT / cache).resolve())
    env.update(
        PLAYWRIGHT_BROWSERS_PATH=env.get("PLAYWRIGHT_BROWSERS_PATH", str(Path.home() / "Library/Caches/ms-playwright")),
        COPYFILE_DISABLE="1",
        CARGO_HOME=env.get("CARGO_HOME", str(Path.home() / ".cargo")),
        RUSTUP_HOME=env.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
        CARGO_TARGET_DIR=str(ROOT / "target/verify/cargo"), CARGO_PROFILE_DEV_DEBUG="0", CARGO_PROFILE_TEST_DEBUG="0",
        CARGO_INCREMENTAL="0", CARGO_TERM_COLOR="never", RUNTAP_REVISION=revision,
        npm_config_cache=env.get("npm_config_cache", str(Path.home() / ".npm")),
    )
    pinned = out / "catalog.tar.gz"
    stage_catalog(catalog, pinned, Path.cwd())
    runtime = out / "runtime"
    bundle = out / f"runtap-macos-arm64-{revision[:12]}.tar.gz"
    with (out / "prepare.log").open("w") as log:
        def run(*args):
            logged(log, args, env)

        run("node", "-e", "if (process.versions.node.split('.')[0] !== '24') throw Error('Use Node.js 24')")
        for folder in ("sdk", MCP):
            run("npm", "ci", "--prefix", folder, "--include=dev", "--ignore-scripts",
                "--prefer-offline", "--no-audit", "--no-fund")
        run(MCP / "node_modules/.bin/playwright", "install", "--only-shell", "chromium")
        executable = subprocess.check_output([
            "node", "--input-type=module", "-e",
            'import {chromium} from "playwright"; const server = await chromium.launchServer(); '
            "console.log(server.process().spawnfile); await server.close()",
        ], text=True, cwd=MCP, env=env).strip()
        run(sys.executable, "deploy/local/package.py", runtime)
        archive, = runtime.glob("*.tar.gz")
        run(sys.executable, "deploy/local/distribute.py", archive, pinned, out / "Runtap")
        distribution = out / "Runtap"
        files = {str(path.relative_to(distribution)): path for path in distribution.rglob("*") if path.is_file()}
        write_archive(bundle, "Runtap", files, {"install"})
        with tarfile.open(out / "Runtap/runtap.tar.gz") as files:
            files.extractall(runtime, filter="data")
        with tarfile.open(out / "Runtap/catalog.tar.gz") as files:
            files.extractall(out / "feed", filter="data")
        run(*CARGO, "--no-run")
    binary = runtime / "runtap"
    info = json.loads((binary / "release.json").read_text())
    if (info["source"], info["source_clean"], info["version"]) != (revision, True, f"runtap {version(revision, Path.cwd())}"):
        raise ValueError(f"Unexpected runtime metadata {info}")
    browser = str((MCP / "node_modules/playwright/index.mjs").resolve())
    assets = str(binary / "libexec/runner")
    env.update(
        RUNTAP_PROVIDER_BROWSER_NODE="node", RUNTAP_PROVIDER_PLAYWRIGHT=browser, RUNTAP_PROVIDER_CHROMIUM=executable,
        RUNTAP_BROWSER_MODULE=browser, RUNTAP_MCP_BROWSER_MODULE=browser, RUNTAP_CLI_PLAYWRIGHT=browser,
        RUNTAP_BROWSER_EXECUTABLE=executable, RUNTAP_MCP_BROWSER_EXECUTABLE=executable,
        RUNTAP_CLI_CHROMIUM=executable, RUNTAP_TEST_CHROMIUM=executable,
        RUNTAP_RUNNER_ASSETS=assets, RUNTAP_TEST_ASSETS=assets, RUNTAP_CLI_TEST_BIN=str(binary / "runtap"),
        RUNTAP_DISTRIBUTION=str(bundle), RUNTAP_DISTRIBUTION_SHA=sha256(bundle),
    )
    (out / "SHA256SUMS").write_text(f"{env['RUNTAP_DISTRIBUTION_SHA']}  {bundle.name}\n")
    return env


def command(name, env, out):
    binary = env["RUNTAP_CLI_TEST_BIN"]
    runtime = out / "Runtap/runtap.tar.gz"
    if name in ("connection", "first-run"):
        env["RUNTAP_CATALOG_DIR"] = str(out / "feed")
    if name == "source":
        del env["RUNTAP_RUNNER_ASSETS"], env["RUNTAP_TEST_ASSETS"]
    if name == "release":
        return [sys.executable, "deploy/local/prove.py", runtime, "--sha256", sha256(runtime)]
    if name == "installed":
        return ["sh", "deploy/local/prove-install.sh", env["RUNTAP_DISTRIBUTION"]]
    if name == "sdk":
        return ["node", "--test", "--test-reporter=tap", *sorted(Path("sdk/tests").resolve().glob("*.test.ts"))]
    if name in ("remote", "providers", "sso"):
        script = {"remote": MCP / "remote.sh", "providers": "tests/journeys/provider-oauth/verify.sh",
                  "sso": "tests/journeys/sso/verify.sh"}
        return ["sh", script[name]]
    if name in ("jobs", "runner"):
        return [*CARGO, "--test", name, "--", "--ignored", "--test-threads=1"]
    if name == "project-cli":
        return [*CARGO, "--test", "project_cli", "--", "--ignored"]
    if name == "portfolio":
        return ["node", "--test", "--test-reporter=tap", "--test-concurrency=1", *sorted((MCP / "packed").glob("*.test.mjs"))]
    if name == "runner-extra":
        return [*CARGO, "--lib", "--", "--ignored", "--test-threads=1", "retired_tool_can",
                "scheduled_app_runs_recover", "broken_catalog_source_leaves", "busy_app_does",
                "jobs::web::plan::tests::", "review_pins_source", "claimed_workspace_install",
                "restoring_job_storage", "saturated_runner", "busy_claim_read", "event_tools_take", "approval_changes_during_runner",
                "token_rotation_while_child_start", "workflow_commit_reads_links"]
    direct = {
        "source": [*CARGO, "--", "--test-threads=1"],
        "unit": [*CARGO, "--lib", "--", "--test-threads=2"],
        "clippy": ["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"],
        "updates": [*CARGO, "--lib", "service::updates::tests::", "--", "--ignored"],
        "version": [binary, "--version"],
        "sdk-types": ["npm", "--prefix", "sdk", "run", "typecheck"],
        "cli": ["node", "tests/journeys/hosted-cli/verify.mjs"],
        "approvals": ["node", MCP / "direct-approval.mjs", binary],
        "workspace-restart": ["node", MCP / "workspace-restart.mjs", binary],
        "telemetry": [sys.executable, "tests/journeys/otlp/verify.py", binary],
        "signals": [sys.executable, "tests/journeys/otlp/verify_signals.py", binary],
        "diagnostics": ["node", FIXTURES / "operator-activity.mjs", binary, env["RUNTAP_DASHBOARD_SCREENSHOTS"]],
    }
    if name in direct:
        return direct[name]
    if name in ("programs", "approval-entrypoints", "tool-input", "groups", "mcp", "connection"):
        script = {"approval-entrypoints": "approval", "mcp": "verify"}.get(name, name)
        return ["node", f"src/mcp/fixtures/{script}.mjs", binary]
    script = {"forms": "tool-elicitation-browser", "catalog": "dashboard-first-run", "first-run": "dashboard-first-run",
              "lifecycle": "app-lifecycle-browser", "git": "git-deploy"}.get(name, name)
    return ["node", FIXTURES / f"{script}.mjs", binary]


def run_checks(names, env, out):
    failed = []
    for name in names:
        start = time.monotonic()
        log = out / f"{name}.log"
        try:
            with tempfile.TemporaryDirectory(prefix="rt-", dir="/tmp") as home, log.open("w") as output:
                screenshots = str(out / "screens" / name)
                settings = dict(env, HOME=home, TMPDIR=home, RUNTAP_DASHBOARD_SCREENSHOTS=screenshots,
                                RUNTAP_MCP_BROWSER_EVIDENCE=screenshots)
                args = command(name, settings, out)
                logged(output, args, settings, cwd="sdk" if name == "sdk" else ".")
            minimum = {"unit": 186, "source": 215, "project-cli": 2, "runner-extra": 25, "jobs": 35, "runner": 1,
                       "updates": 2, "providers": 16, "remote": 1, "sso": 1}.get(name)
            if minimum:
                count = sum(map(int, re.findall(r"test result: ok\. (\d+) passed", log.read_text())))
                if count < minimum:
                    raise ValueError(f"{name} ran only {count} of at least {minimum} tests")
            if name in ("sdk", "portfolio"):
                report = log.read_text()
                passed = re.search(r"^# pass (\d+)$", report, re.MULTILINE)
                total = re.search(r"^# tests (\d+)$", report, re.MULTILINE)
                minimum = 15 if name == "portfolio" else 12
                if not passed or not total or total[1] != passed[1] or int(passed[1]) < minimum:
                    raise ValueError(f"{name} must pass all cases (at least {minimum})")
                if re.search(r"^# (?:skipped|todo|cancelled) [1-9]", report, re.MULTILINE):
                    raise ValueError(f"{name} must exercise all cases")
            if clean_revision(Path.cwd()) != env["RUNTAP_REVISION"]:
                raise ValueError("The checkout changed during verification")
            state = "passed"
        except (ValueError, subprocess.CalledProcessError) as error:
            failed.append(name)
            state = "failed"
            print(f"{error} — see {log}", file=sys.stderr)
        receipt = f"{env['RUNTAP_REVISION']}\t{name}\t{state}"
        with (out / "checks.tsv").open("a") as summary:
            print(receipt, file=summary)
        print(f"{name}: {state} in {time.monotonic()-start:.1f}s", flush=True)
    return failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", type=Path, required=True)
    parser.add_argument("--only", nargs="+", choices=CHECKS, metavar="CHECK",
                        help="Build and run selected checks. Choices include " + ", ".join(CHECKS))
    args = parser.parse_args()
    catalog = args.catalog.resolve()
    revision = clean_revision()
    root = ROOT / "target/verify" / revision[:12]
    root.mkdir(parents=True, exist_ok=True)
    out = Path(tempfile.mkdtemp(dir=root, prefix="run-"))
    print(f"Building {revision} into {out}", flush=True)
    with (root.parent / "lock").open("a") as lock, tempfile.TemporaryDirectory(dir=out) as checkout:
        fcntl.flock(lock, fcntl.LOCK_EX)
        subprocess.run(["git", "clone", "--quiet", "--no-checkout", ROOT, checkout], check=True)
        subprocess.run(["git", "switch", "--quiet", "--detach", revision], cwd=checkout, check=True)
        os.chdir(checkout)
        try:
            verify(args.only, out, catalog, revision)
        finally:
            os.chdir(ROOT)


def verify(selected, out, catalog, revision):
    env = prepare(out, catalog, revision)
    if clean_revision(Path.cwd()) != revision:
        raise ValueError("The checkout changed during preparation")
    if selected:
        failed = run_checks(selected, env, out)
    else:
        failed = run_checks(FIRST, env, out)
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = [pool.submit(run_checks, lane, env, out) for lane in LANES]
            for job in jobs:
                failed.extend(job.result())
    if failed:
        sys.exit("Failed checks: " + ", ".join(failed))
    print(f"Passed {len(selected or CHECKS)} checks for {revision}. Evidence in {out}")


if __name__ == "__main__":
    main()
