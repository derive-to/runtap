#!/usr/bin/env python3
"""Prove the extracted Local CLI from clean macOS ARM64 profiles."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import time
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release import ROOT, sha256

FILES = {
    "libexec/runtap", "libexec/runner/esbuild", "libexec/runner/workerd",
    "licenses/esbuild.txt", "licenses/workerd.txt", "runtap", "release.json",
}
APP = """import { defineApp } from "@runtap/sdk";

export default defineApp({
  name: "Packaged proof",
  tools: {
    echo: {
      input: {type: "object", properties: {message: {type: "string"}}, required: ["message"]},
      run: async (_ctx, {message}) => ({message}),
    },
  },
});
"""


def unpack(archive, directory):
    with tarfile.open(archive, "r:gz") as bundle:
        members = bundle.getmembers()
        expected = {"runtap/" + name for name in FILES | {"SHA256SUMS"}}
        assert len(members) == len(expected)
        assert all(member.isfile() for member in members)
        assert {member.name for member in members} == expected
        bundle.extractall(directory, filter="data")
    root = directory / "runtap"
    checksums = {}
    for line in (root / "SHA256SUMS").read_text().splitlines():
        digest, name = line.split("  ", 1)
        checksums[name] = digest
    assert checksums.keys() == FILES
    pins = json.loads((ROOT / "deploy/runner.json").read_text())["macos-arm64"]
    for name, pin in pins.items():
        assert checksums["libexec/runner/" + name] == pin["sha256"], name
    for name, digest in checksums.items():
        with (root / name).open("rb") as stream:
            assert hashlib.file_digest(stream, "sha256").hexdigest() == digest, name
    return root


def resident_kib(origin):
    port = urlsplit(origin).port
    listener = subprocess.check_output(
        ["/usr/sbin/lsof", "-a", "-nP", "-t", f"-iTCP:{port}", "-sTCP:LISTEN"], text=True
    ).strip()
    resident = subprocess.check_output(["/bin/ps", "-o", "rss=", "-p", listener], text=True)
    return int(resident.strip())


def exercise(launcher, directory, full):
    profile = directory / "clean profile"
    source = directory / "app.ts"
    source.write_text(APP)
    env = {key: value for key, value in os.environ.items() if not key.startswith("RUNTAP_")}
    env["HOME"] = str(directory)
    env["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"

    def cli(*args):
        return subprocess.check_output(
            [launcher, "--profile", profile, *args], cwd=directory, env=env, text=True, timeout=30
        )

    def call(app, tool, value=None):
        return json.loads(cli("app", "call", app, tool, "--input", json.dumps(value or {})))

    message = "from the clean packaged CLI"
    started = time.monotonic()
    try:
        boot = cli("start")
        boot_ms = (time.monotonic() - started) * 1000
        origin = next(line[6:] for line in boot.splitlines() if line.startswith("Ready "))
        idle_kib = resident_kib(origin)
        install_started = time.monotonic()
        cli("app", "install", "ledger", "ledger")
        activation_ms = (time.monotonic() - install_started) * 1000
        assert call("ledger", "record", {"message": message}) == {"id": 1, "saved": message}
        setup_ms = boot_ms + (time.monotonic() - install_started) * 1000
        if full:
            cli("app", "create", "author")
            staged = json.loads(cli("app", "stage", "author", source))
            cli("app", "publish", "author", staged["revision"])
            assert call("author", "echo", {"message": message}) == {"message": message}
            cli("restart")
            assert call("author", "echo", {"message": message}) == {"message": message}
            assert call("ledger", "list") == {"notes": [{"id": 1, "message": message}]}
        cli("stop")
        launch = time.monotonic()
        cli("start")
        assert call("ledger", "list") == {"notes": [{"id": 1, "message": message}]}
        first_call_ms = (time.monotonic() - launch) * 1000
        return boot_ms, activation_ms, setup_ms, first_call_ms, idle_kib
    finally:
        if profile.exists():
            cli("stop")


def prove(archive, trials, expected_sha):
    if expected_sha and sha256(archive) != expected_sha:
        raise ValueError("Archive SHA-256 did not match the supplied digest")
    with tempfile.TemporaryDirectory(prefix="runtap-local-proof-", dir="/tmp") as scratch:
        directory = Path(scratch)
        root = unpack(archive, directory)
        launcher = directory / "command link"
        launcher.symlink_to(Path("runtap") / "runtap")
        release = (root / "release.json").read_text().strip()
        assert json.loads(release)["version"] == subprocess.check_output(
            [launcher, "--version"], text=True
        ).strip()
        print(release, flush=True)
        measurements = []
        for index in range(trials):
            with tempfile.TemporaryDirectory(prefix="trial-", dir=directory) as trial:
                measurement = exercise(launcher, Path(trial), full=index == 0)
                measurements.append(measurement)
                boot, activation, setup, launch, resident = measurement
                print(
                    f"trial {index + 1} · boot {boot:.1f} ms · activation {activation:.1f} ms · "
                    f"clean setup to result {setup:.1f} ms · launch to result {launch:.1f} ms · "
                    f"idle host RSS {resident} KiB",
                    flush=True,
                )
        for field, label in [(0, "boot"), (1, "activation"), (2, "clean setup to result"),
                             (3, "launch to installed app result")]:
            ordered = sorted(sample[field] for sample in measurements)
            if trials >= 20:
                print(f"{label} p95 {ordered[math.ceil(0.95 * trials) - 1]:.1f} ms")
            else:
                print(f"{label} max {ordered[-1]:.1f} ms")
        print(f"PASS clean profile, authored and bundled apps, restart · {trials} trials")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--trials", type=int, default=1)
    parser.add_argument("--sha256")
    args = parser.parse_args()
    if args.trials < 1:
        parser.error("--trials must be positive")
    prove(args.archive.resolve(), args.trials, args.sha256)
