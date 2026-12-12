"""Publish signed Windows updates from merged main. Run from the signing PC."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import tomllib
import traceback
from datetime import datetime

REPO = "ProtonDev-sys/protonncord-phoenix"
ASSETS = ("ProtonnCord-Setup.exe", "update.json", "update.json.sig")


def output(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd, encoding="utf-8").strip()


def api(path):
    return json.loads(output("gh", "api", f"repos/{REPO}/{path}"))


def version_after(tag, manifest):
    major, minor, patch = map(int, tag[1:].split("."))
    current = tuple(map(int, manifest.split(".")))
    return ".".join(map(str, max(current, (major, minor, patch + 1))))


def publish(folder, tag, head, log):
    def run(*args):
        subprocess.run(args, cwd=folder, check=True, stdout=log, stderr=subprocess.STDOUT)

    run("git", "clone", "--quiet", "--single-branch", "--branch", "main",
        f"https://github.com/{REPO}.git", ".")
    if output("git", "rev-parse", "HEAD", cwd=folder) != head:
        raise RuntimeError("main moved before checkout. Retry next run.")
    run("git", "merge-base", "--is-ancestor", tag, head)
    commits = output("git", "rev-list", "--first-parent", f"{tag}..{head}", cwd=folder)
    if not any(pr["merged_at"] and pr["base"]["ref"] == "main"
               for sha in commits.splitlines() for pr in api(f"commits/{sha}/pulls")):
        print("No merged PRs since", tag, file=log)
        return

    cargo = folder / "Cargo.toml"
    source = cargo.read_text(encoding="utf-8")
    current = tomllib.loads(source)["workspace"]["package"]["version"]
    version = version_after(tag, current)
    if version != current:
        line = f'version = "{current}"'
        if source.count(line) != 1:
            raise ValueError("Cannot locate unique workspace version")
        cargo.write_text(source.replace(line, f'version = "{version}"'), encoding="utf-8")
    if output("git", "tag", "--list", f"v{version}", cwd=folder):
        raise RuntimeError(f"Tag v{version} already exists")
    print(f"Building {version} at {head}", file=log, flush=True)
    run("cargo", "test", "--workspace")
    run("cargo", "xtask", "release")
    dist = folder / "target" / "dist"
    manifest = json.loads((dist / "update.json").read_bytes())
    setup = (dist / ASSETS[0]).read_bytes()
    if manifest != dict(version=version, size=len(setup), sha256=hashlib.sha256(setup).hexdigest()):
        raise RuntimeError("Installer and signed manifest disagree")
    if latest() != tag or main_head() != head:
        raise RuntimeError("Latest release or main moved during the build. Retry next run.")
    run("gh", "release", "create", f"v{version}", *(dist / name for name in ASSETS),
        "--repo", REPO, "--target", head, "--title", f"ProtonnCord {version}",
        "--generate-notes", "--notes-start-tag", tag)


def latest():
    return api("releases/latest")["tag_name"]


def main_head():
    return api("git/ref/heads/main")["object"]["sha"]


def check(log):
    tag, head = latest(), main_head()
    print(datetime.now().isoformat(), tag, head, file=log, flush=True)
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag):
        raise ValueError(f"Unexpected latest release {tag}")
    if api(f"compare/{tag}...{head}")["status"] == "identical":
        print("Already released.", file=log)
        return
    with tempfile.TemporaryDirectory(prefix="phoenix-release-") as temp:
        publish(Path(temp), tag, head, log)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--log", type=Path, required=True)
    args = parser.parse_args()
    os.environ.pop("PROTONCORD_PREBUILT", None)
    os.environ.pop("CARGO_TARGET_DIR", None)
    os.environ["GH_PROMPT_DISABLED"] = "1"
    with args.log.open("a", encoding="utf-8") as log:
        try:
            check(log)
        except Exception:
            traceback.print_exc(file=log)
            raise
