#!/usr/bin/env python3
"""Pair verified release archives without rebuilding either project."""
import argparse
import hashlib
from pathlib import Path
import shutil
import tarfile


def assemble(platform, catalog, output):
    output.mkdir()
    with (output / "SHA256SUMS").open("x") as checksums:
        for name, archive in (("runtap.tar.gz", platform), ("catalog.tar.gz", catalog)):
            with tarfile.open(archive, "r:gz") as bundle:
                required = "runtap/runtap" if archive == platform else "index.json"
                seen = set()
                for entry in bundle:
                    path = Path(entry.name)
                    if not entry.isfile() or path.is_absolute() or ".." in path.parts or path in seen:
                        raise ValueError(f"Unexpected member {entry.name}")
                    seen.add(path)
                if Path(required) not in seen:
                    raise ValueError(f"Missing {required}")
            destination = output / name
            shutil.copyfile(archive, destination)
            with destination.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            print(f"{digest}  {name}", file=checksums)
    root = Path(__file__).resolve().parents[2]
    shutil.copy2(root / "deploy/local/install", output / "install")
    guides = ["README.md", "SELF-HOST.md", "ARCHITECTURE.md", "sdk/README.md"]
    for path in [*(root / name for name in guides), *sorted((root / "docs").glob("*.md"))]:
        destination = output / path.relative_to(root)
        destination.parent.mkdir(exist_ok=True)
        shutil.copyfile(path, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", type=Path)
    parser.add_argument("catalog", type=Path)
    parser.add_argument("output", type=Path)
    assemble(**vars(parser.parse_args()))
