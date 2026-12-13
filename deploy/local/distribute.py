#!/usr/bin/env python3
"""Pair verified release archives without rebuilding either project."""
import argparse
from pathlib import Path
import shutil
import sys
import tarfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from release import ROOT, guides, sha256


def assemble(platform, catalog, output):
    output.mkdir()
    with (output / "SHA256SUMS").open("x") as checksums:
        for name, archive in (("runtap.tar.gz", platform), ("catalog.tar.gz", catalog)):
            destination = output / name
            shutil.copyfile(archive, destination)
            with tarfile.open(destination, "r:gz") as bundle:
                required = "runtap/runtap" if archive == platform else "index.json"
                seen = set()
                for entry in bundle:
                    path = Path(entry.name)
                    if not entry.isfile() or path.is_absolute() or ".." in path.parts or path in seen:
                        raise ValueError(f"Unexpected member {entry.name}")
                    seen.add(path)
                if Path(required) not in seen:
                    raise ValueError(f"Missing {required}")
            print(f"{sha256(destination)}  {name}", file=checksums)
    shutil.copy2(ROOT / "deploy/local/install", output / "install")
    for path in guides(ROOT):
        destination = output / path.relative_to(ROOT)
        destination.parent.mkdir(exist_ok=True)
        shutil.copyfile(path, destination)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("platform", type=Path)
    parser.add_argument("catalog", type=Path)
    parser.add_argument("output", type=Path)
    assemble(**vars(parser.parse_args()))
