#!/usr/bin/env python3
"""Build a Linux distribution from the current commit and pinned independent catalog."""
import argparse
import gzip
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from release import ROOT, catalog_digest, clean_revision, sha256, version

HOST_FILES = (
    "runtap-host", "compose.yaml", "Caddyfile", "apparmor.yaml",
    "runner/apparmor", "runner/seccomp.json", "runner/seccomp-LICENSE",
)


def image_metadata(image, revision):
    with tarfile.open(image, "r:gz") as archive:
        entry, = json.load(archive.extractfile("manifest.json"))
        tag, = entry["RepoTags"]
        config = json.load(archive.extractfile(entry["Config"]))
        if config["os"] != "linux" or config["architecture"] not in ("amd64", "arm64"):
            raise ValueError("Expected a native Linux AMD64 or ARM64 image.")
        if "RUNTAP_CATALOG_DIR=/opt/runtap/catalog" not in config["config"]["Env"]:
            raise ValueError("Build the image with --target with-catalog.")
        labels = config["config"]["Labels"]
        if labels.get("org.opencontainers.image.revision") != revision:
            raise ValueError("The saved image does not match the release revision")
        return tag, "linux/" + config["architecture"]


def assemble(image, output, revision, tag, platform):
    if image_metadata(image, revision) != (tag, platform):
        raise ValueError("Unexpected image tag or platform")
    metadata = {
        "IMAGE": tag, "PLATFORM": platform, "VERSION": version(revision),
        "SHA256SUMS": f"{sha256(image)}  image.tar.gz",
    }
    docs = ["README.md", "SELF-HOST.md", "ARCHITECTURE.md", "sdk/README.md"]
    with tarfile.open(output, "x:gz", compresslevel=1) as bundle:
        def add(source, name):
            member = tarfile.TarInfo(f"Runtap/{name}")
            member.mode = 0o755 if name == "runtap-host" else 0o644
            member.size = source.stat().st_size
            with source.open("rb") as stream:
                bundle.addfile(member, stream)

        for name in HOST_FILES:
            add(HERE / name, name)
        for name in docs:
            add(ROOT / name, name)
        for path in sorted((ROOT / "docs").glob("*.md")):
            add(path, f"docs/{path.name}")
        add(image, "image.tar.gz")
        for name, value in metadata.items():
            member = tarfile.TarInfo(f"Runtap/{name}")
            data = (value + "\n").encode()
            member.size = len(data)
            bundle.addfile(member, io.BytesIO(data))


def build(catalog, output):
    digest = catalog_digest(catalog)
    revision = clean_revision()
    platform = subprocess.check_output(
        ["docker", "version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"], text=True
    ).strip()
    if platform not in ("linux/amd64", "linux/arm64"):
        raise ValueError("Use a native Linux AMD64 or ARM64 Docker engine")
    tag = f"runtap:{revision[:12]}-{platform.split('/')[1]}-{digest[:12]}"
    output.mkdir(parents=True, exist_ok=True)
    package = output / f"runtap-{platform.replace('/', '-')}-{revision[:12]}.tar.gz"
    with tempfile.TemporaryDirectory(dir=output) as scratch:
        stage = Path(scratch)
        context = stage / "context"
        source = stage / "source.tar"
        subprocess.run(["git", "archive", "-o", source, revision], check=True, cwd=ROOT)
        with tarfile.open(source) as files:
            files.extractall(context, filter="data")
        with tarfile.open(catalog, "r:gz") as files:
            files.extractall(context / "catalog-release", filter="data")
        subprocess.run([
            "docker", "build", "--platform", platform, "--target", "with-catalog",
            "--build-arg", f"RUNTAP_REVISION={revision}", "--tag", tag,
            "--label", f"org.opencontainers.image.version={version(revision)}",
            "-f", context / "deploy/self-host/Dockerfile", context,
        ], check=True)
        identity = subprocess.check_output([
            "docker", "run", "--rm", "--network=none", "--read-only",
            "--cap-drop=ALL", tag, "--version",
        ], text=True).strip()
        if identity != f"runtap {version(revision)}":
            raise ValueError("The compiled runtime does not match the release revision")
        image = stage / "image.tar.gz"
        with subprocess.Popen(["docker", "save", tag], stdout=subprocess.PIPE) as docker:
            with gzip.open(image, "wb", compresslevel=1) as stream:
                shutil.copyfileobj(docker.stdout, stream)
            if docker.wait():
                raise RuntimeError("Could not save the release image")
        assemble(image, stage / package.name, revision, tag, platform)
        if clean_revision() != revision:
            raise ValueError("The checkout changed during packaging")
        (stage / package.name).replace(package)
    print(f"{sha256(package)}  {package}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=Path("dist"))
    args = parser.parse_args()
    build(args.catalog.resolve(), args.output.resolve())
