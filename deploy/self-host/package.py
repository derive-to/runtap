#!/usr/bin/env python3
"""Build a Linux distribution from the current commit and pinned independent catalog."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from release import clean_revision, guides, sha256, snapshot, stage_catalog, version, write_archive

HOST_FILES = (
    "runtap-host", "compose.yaml", "Caddyfile", "apparmor.yaml",
    "runner/apparmor", "runner/seccomp.json", "runner/seccomp-LICENSE",
)


def image_metadata(image, revision, stamp, image_id):
    with tarfile.open(image, "r:gz") as archive:
        entry, = json.load(archive.extractfile("manifest.json"))
        tag, = entry["RepoTags"]
        raw = archive.extractfile(entry["Config"]).read()
        if "sha256:" + hashlib.sha256(raw).hexdigest() != image_id:
            manifest, = json.load(archive.extractfile("index.json"))["manifests"]
            if manifest["digest"] != image_id:
                raise ValueError("The exported image is not the build that passed verification")
        config = json.loads(raw)
        if config["os"] != "linux" or config["architecture"] not in ("amd64", "arm64"):
            raise ValueError("Expected a native Linux AMD64 or ARM64 image.")
        if "RUNTAP_CATALOG_DIR=/opt/runtap/catalog" not in config["config"]["Env"]:
            raise ValueError("Build the image with --target with-catalog.")
        labels = config["config"]["Labels"]
        if (labels.get("org.opencontainers.image.revision") != revision
                or labels.get("org.opencontainers.image.version") != stamp):
            raise ValueError("The saved image does not match the release revision")
        return tag, "linux/" + config["architecture"]


def verify_catalog(image_id, pinned):
    with tarfile.open(pinned, "r:gz") as archive:
        checksums = "".join(
            f"{hashlib.file_digest(archive.extractfile(item), 'sha256').hexdigest()}  {item.name}\n"
            for item in archive if item.isfile()
        )
    subprocess.run([
        "docker", "run", "--rm", "-i", "--pull=never", "--network=none", "--read-only", "--cap-drop=ALL",
        "--workdir=/opt/runtap/catalog", "--entrypoint=sha256sum", image_id,
        "--check", "--strict", "--quiet", "-",
    ], input=checksums, text=True, check=True)


def assemble(root, image, output, stamp, tag, platform):
    files = {name: root / "deploy/self-host" / name for name in HOST_FILES}
    files.update({str(path.relative_to(root)): path for path in guides(root)})
    files.update({
        "IMAGE": f"{tag}\n".encode(), "PLATFORM": f"{platform}\n".encode(),
        "VERSION": f"{stamp}\n".encode(), "image.tar.gz": image,
        "SHA256SUMS": f"{sha256(image)}  image.tar.gz\n".encode(),
    })
    write_archive(output, "Runtap", files, {"runtap-host"})


def build(catalog, output):
    revision = clean_revision()
    platform = subprocess.check_output(
        ["docker", "version", "--format", "{{.Server.Os}}/{{.Server.Arch}}"], text=True
    ).strip()
    if platform not in ("linux/amd64", "linux/arm64"):
        raise ValueError("Use a native Linux AMD64 or ARM64 Docker engine")
    output.mkdir(parents=True, exist_ok=True)
    package = output / f"runtap-{platform.replace('/', '-')}-{revision[:12]}.tar.gz"
    if package.exists():
        raise FileExistsError(f"Keep {package} for restore. Choose another --output directory.")
    with tempfile.TemporaryDirectory(dir=output) as scratch:
        stage = Path(scratch)
        context = snapshot(stage, revision)
        stamp = version(revision, context)
        pinned = stage / "catalog.tar.gz"
        digest = stage_catalog(catalog, pinned, context)
        pinned = pinned.rename(context / f"catalog-{digest}.tar.gz")
        iid = stage / "image.id"
        subprocess.run([
            "docker", "build", "--platform", platform, "--target", "with-catalog",
            "--build-arg", f"RUNTAP_REVISION={revision}", "--iidfile", iid,
            "--label", f"org.opencontainers.image.version={stamp}",
            "-f", context / "deploy/self-host/Dockerfile", context,
        ], check=True)
        image_id = iid.read_text().strip()
        tag = "runtap:build-" + image_id.removeprefix("sha256:")
        subprocess.run(["docker", "tag", image_id, tag], check=True)
        identity = subprocess.check_output([
            "docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
            "--cap-drop=ALL", image_id, "--version",
        ], text=True).strip()
        if identity != f"runtap {stamp}":
            raise ValueError("The compiled runtime does not match the release revision")
        verify_catalog(image_id, pinned)
        image = stage / "image.tar.gz"
        with subprocess.Popen(["docker", "save", tag], stdout=subprocess.PIPE) as docker:
            with gzip.GzipFile(image, "wb", mtime=0, compresslevel=1) as stream:
                shutil.copyfileobj(docker.stdout, stream)
            if docker.wait():
                raise RuntimeError("Could not save the release image")
        if image_metadata(image, revision, stamp, image_id) != (tag, platform):
            raise ValueError("Unexpected image tag or platform")
        assemble(context, image, stage / package.name, stamp, tag, platform)
        if clean_revision() != revision:
            raise ValueError("The checkout changed during packaging")
        package.hardlink_to(stage / package.name)
    print(f"{sha256(package)}  {package}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--catalog", type=Path, required=True)
    parser.add_argument("--output", type=Path, default=Path("dist"))
    args = parser.parse_args()
    build(args.catalog.resolve(), args.output.resolve())
