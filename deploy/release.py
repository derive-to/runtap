"""Release inputs shared by both platforms."""
import hashlib
from pathlib import Path
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[1]


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def catalog_digest(path):
    digest, filename = (ROOT / "deploy/catalog.lock").read_text().split()
    if sha256(path) != digest:
        raise ValueError(f"Expected {filename} with SHA-256 {digest}")
    return digest


def clean_revision():
    if subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT):
        raise ValueError("Build the release from a clean Git checkout")
    return subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()


def version(revision):
    package = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]
    return f"{package['version']}+{revision[:12]}"
