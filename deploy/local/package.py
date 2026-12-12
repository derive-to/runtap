#!/usr/bin/env python3
"""Build a relocatable Runtap archive for macOS ARM64."""

import argparse
import gzip
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
ASSETS = {
    "esbuild": (
        "https://registry.npmjs.org/@esbuild/darwin-arm64/-/darwin-arm64-0.28.2.tgz",
        "1980cde09749094452b20d36ff267585ccb3f72749c7bc97291cd9996ccf5a2a",
        "10b6243df618d374bb2d5c9cfbe7052e1405f6aa4e53a6164f11a91b9f2e1384",
    ),
    "workerd": (
        "https://registry.npmjs.org/@cloudflare/workerd-darwin-arm64/-/workerd-darwin-arm64-1.20261117.1.tgz",
        "287a6aa5d9a93e79f374cbe9a532cf7102d62c4cb8a119729bc1a5f42838c124",
        "16b474b900aed8c5ee321c12e3a591e36879fce446cf3bf614dcfe3ff6c158b2",
    ),
}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def stage_asset(name, description, output):
    url, archive_digest, binary_digest = description
    archive = output.parent / (name + ".tgz")
    subprocess.run(["curl", "--fail", "--silent", "--show-error", "--location",
                    "--output", str(archive), url], check=True)
    if sha256(archive) != archive_digest:
        raise ValueError(f"{name} download did not match the pinned archive")
    with tarfile.open(archive, "r:gz") as source:
        member = source.getmember("package/bin/" + name)
        if not member.isfile():
            raise ValueError(f"{name} bundle entry is not a regular file")
        with source.extractfile(member) as stream, output.open("xb") as target:
            shutil.copyfileobj(stream, target)
    if sha256(output) != binary_digest:
        raise ValueError(f"{name} executable did not match the runner pin")
    archive.unlink()


def write_archive(output, files):
    with output.open("wb") as stream:
        with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0, compresslevel=6) as compressed:
            with tarfile.open(fileobj=compressed, mode="w") as archive:
                for name, path in sorted(files.items()):
                    entry = tarfile.TarInfo(f"runtap/{name}")
                    entry.size = path.stat().st_size
                    entry.mode = 0o755 if name == "runtap" or name.startswith("libexec/") else 0o644
                    with path.open("rb") as content:
                        archive.addfile(entry, content)


def build_binary(environment):
    command = ["cargo", "build", "--release", "--locked", "--bin", "runtap", "--message-format=json"]
    executable = None
    with subprocess.Popen(command, cwd=ROOT, env=environment, stdout=subprocess.PIPE, text=True) as cargo:
        for line in cargo.stdout:
            record = json.loads(line)
            if record["reason"] == "compiler-message":
                sys.stderr.write(record["message"].get("rendered") or "")
            if (
                record["reason"] == "compiler-artifact" and record.get("executable")
                and record["target"]["name"] == "runtap" and record["target"]["kind"] == ["bin"]
            ):
                executable = Path(record["executable"])
        if cargo.wait():
            raise subprocess.CalledProcessError(cargo.returncode, command)
    if executable is None:
        raise ValueError("Cargo did not report the built executable")
    return executable


def build(destination):
    if (platform.system(), platform.machine()) != ("Darwin", "arm64"):
        raise ValueError("Build the Local archive on macOS ARM64")
    rustc = os.environ.get("RUSTC", "rustc")
    environment = {**os.environ, "RUSTC": rustc}
    compiler = subprocess.check_output([rustc, "--version"], cwd=ROOT, env=environment, text=True).strip()
    if compiler.split()[1] != "1.96.0":
        raise ValueError("The Local archive build uses Rust 1.96.0")
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    source_changes = subprocess.check_output(
        ["git", "status", "--short", "--", "Cargo.toml", "Cargo.lock", "build.rs", "src", "web",
         "catalog", "sdk/src", "deploy/local"],
        cwd=ROOT, text=True,
    )
    subprocess.run(
        ["npm", "ci", "--prefix", "web", "--include=dev", "--ignore-scripts", "--no-audit", "--no-fund"],
        cwd=ROOT, env=environment, check=True,
    )
    subprocess.run(["npm", "run", "build", "--prefix", "web"], cwd=ROOT, env=environment, check=True)
    target = build_binary(environment)

    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="runtap-package-", dir=destination) as scratch:
        stage = Path(scratch)
        binary = stage / "runtap"
        shutil.copy2(target, binary)
        subprocess.run(["/usr/bin/lipo", binary, "-verify_arch", "arm64"], check=True)
        version = subprocess.check_output([binary, "--version"], text=True).strip()
        launcher = stage / "launcher"
        shutil.copyfile(HERE / "runtap", launcher)
        files = {"runtap": launcher, "libexec/runtap": binary}
        for name, description in ASSETS.items():
            output = stage / name
            stage_asset(name, description, output)
            files["libexec/runner/" + name] = output
            license_name = name + ".txt"
            license_file = stage / license_name
            shutil.copyfile(HERE / "licenses" / license_name, license_file)
            files["licenses/" + license_name] = license_file
        metadata = stage / "release.json"
        metadata.write_text(json.dumps({
            "version": version, "source": revision, "source_clean": not source_changes,
            "platform": "macos-arm64", "compiler": compiler,
        }, indent=2) + "\n")
        files["release.json"] = metadata
        checksums = stage / "SHA256SUMS"
        checksums.write_text("".join(f"{sha256(path)}  {name}\n" for name, path in sorted(files.items())))
        files["SHA256SUMS"] = checksums
        filename = f"runtap-{version.split()[1]}-macos-arm64-{revision[:12]}.tar.gz"
        archive = stage / filename
        write_archive(archive, files)
        result = destination / filename
        archive.replace(result)
        print(f"{sha256(result)}  {result}")
        print(f"{result.stat().st_size} compressed bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    build(parser.parse_args().output.resolve())
