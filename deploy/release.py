"""Release inputs shared by both platforms."""
import gzip
import hashlib
import io
from pathlib import Path
import shutil
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def guides(root):
    for name in ("README.md", "SELF-HOST.md", "ARCHITECTURE.md", "DEVELOPMENT.md", "sdk/README.md"):
        yield root / name
    yield from sorted((root / "docs").glob("*.md"))


def stage_catalog(source, path, root):
    shutil.copyfile(source, path)
    digest, filename = (root / "deploy/catalog.lock").read_text().split()
    if sha256(path) != digest:
        raise ValueError(f"Expected {filename} with SHA-256 {digest}")
    return digest


def clean_revision(root=ROOT):
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=root):
        raise ValueError("Build the release from a clean Git checkout")
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()


def version(revision, root):
    package = tomllib.loads((root / "Cargo.toml").read_text())["package"]
    return f"{package['version']}+{revision[:12]}"


def snapshot(stage, revision):
    root, archive = stage / "source", stage / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, revision], check=True, cwd=ROOT)
    with tarfile.open(archive) as files:
        files.extractall(root, filter="data")
    return root


def write_archive(output, prefix, files, executables, compression=1):
    with output.open("xb") as stream:
        with gzip.GzipFile(filename="", mode="wb", fileobj=stream, mtime=0, compresslevel=compression) as compressed:
            with tarfile.open(fileobj=compressed, mode="w") as archive:
                for name, source in sorted(files.items()):
                    entry = tarfile.TarInfo(f"{prefix}/{name}")
                    entry.mode = 0o755 if name in executables else 0o644
                    if isinstance(source, bytes):
                        entry.size = len(source)
                        archive.addfile(entry, io.BytesIO(source))
                    else:
                        entry.size = source.stat().st_size
                        with source.open("rb") as content:
                            archive.addfile(entry, content)
