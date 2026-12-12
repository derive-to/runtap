#!/usr/bin/env python3
"""Package one tagged, catalog-enabled Docker image and its Linux operator tools."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import tarfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HOST_FILES = (
    "runtap-host", "compose.yaml", "Caddyfile", "apparmor.yaml",
    "runner/apparmor", "runner/seccomp.json", "runner/seccomp-LICENSE",
)


def image_metadata(image):
    with tarfile.open(image, "r:gz") as archive:
        entry, = json.load(archive.extractfile("manifest.json"))
        tag, = entry["RepoTags"]
        config = json.load(archive.extractfile(entry["Config"]))
        if config["os"] != "linux" or config["architecture"] not in ("amd64", "arm64"):
            raise ValueError("Expected a native Linux AMD64 or ARM64 image.")
        if "RUNTAP_CATALOG_DIR=/opt/runtap/catalog" not in config["config"]["Env"]:
            raise ValueError("Build the image with --target with-catalog.")
        return tag, "linux/" + config["architecture"]


def assemble(image, output):
    tag, platform = image_metadata(image)
    with image.open("rb") as stream:
        checksum = hashlib.file_digest(stream, "sha256").hexdigest()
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
        for name, value in (("IMAGE", tag), ("PLATFORM", platform), ("SHA256SUMS", f"{checksum}  image.tar.gz")):
            member = tarfile.TarInfo(f"Runtap/{name}")
            data = (value + "\n").encode()
            member.size = len(data)
            bundle.addfile(member, io.BytesIO(data))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("output", type=Path)
    assemble(**vars(parser.parse_args()))
