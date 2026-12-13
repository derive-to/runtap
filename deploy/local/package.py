#!/usr/bin/env python3
"""Build a relocatable Runtap archive for macOS ARM64."""

import argparse
import gzip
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
sys.path.insert(0, str(HERE.parent))
from release import ROOT, clean_revision, sha256, snapshot, version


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


def build_binary(source, environment):
    command = ["cargo", "build", "--release", "--locked", "--bin", "runtap", "--message-format=json"]
    executable = None
    with subprocess.Popen(command, cwd=source, env=environment, stdout=subprocess.PIPE, text=True) as cargo:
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
    revision = clean_revision()
    environment["RUNTAP_REVISION"] = revision
    environment.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))

    destination.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="runtap-package-", dir=destination) as scratch:
        stage = Path(scratch)
        source = snapshot(stage, revision)
        target = build_binary(source, environment)
        local = source / "deploy/local"
        binary = stage / "runtap"
        shutil.copy2(target, binary)
        subprocess.run(["/usr/bin/lipo", binary, "-verify_arch", "arm64"], check=True)
        identity = subprocess.check_output([binary, "--version"], text=True).strip()
        if identity != f"runtap {version(revision)}":
            raise ValueError("The compiled runtime does not match the release revision")
        launcher = stage / "launcher"
        shutil.copyfile(local / "runtap", launcher)
        files = {"runtap": launcher, "libexec/runtap": binary}
        assets = stage / "runner"
        subprocess.run(["node", source / "deploy/runner.mjs", "macos-arm64", assets], check=True)
        for name in ("esbuild", "workerd"):
            files["libexec/runner/" + name] = assets / name
            license_name = name + ".txt"
            license_file = stage / license_name
            shutil.copyfile(local / "licenses" / license_name, license_file)
            files["licenses/" + license_name] = license_file
        metadata = stage / "release.json"
        metadata.write_text(json.dumps({
            "version": identity, "source": revision, "source_clean": True,
            "platform": "macos-arm64", "compiler": compiler,
        }, indent=2) + "\n")
        files["release.json"] = metadata
        checksums = stage / "SHA256SUMS"
        checksums.write_text("".join(f"{sha256(path)}  {name}\n" for name, path in sorted(files.items())))
        files["SHA256SUMS"] = checksums
        filename = f"runtap-macos-arm64-{revision[:12]}.tar.gz"
        archive = stage / filename
        write_archive(archive, files)
        result = destination / filename
        if clean_revision() != revision:
            raise ValueError("The checkout changed during packaging")
        archive.replace(result)
        print(f"{sha256(result)}  {result}")
        print(f"{result.stat().st_size} compressed bytes")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    build(parser.parse_args().output.resolve())
