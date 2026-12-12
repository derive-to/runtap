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
    shutil.copy2(Path(__file__).with_name("install"), output / "install")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", type=Path)
    parser.add_argument("catalog", type=Path)
    parser.add_argument("output", type=Path)
    assemble(**vars(parser.parse_args()))
