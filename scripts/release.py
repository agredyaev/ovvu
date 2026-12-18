#!/usr/bin/env python3
"""Build a private native development archive from the clean Git checkout."""
import argparse
import hashlib
import json
import os
import pathlib
import platform
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[1]
FEATURES = "chatgpt-plan,claude-api,copilot-direct,quick-ws,self-update"


def output(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def sha(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def check_clean():
    if output("git", "status", "--porcelain", "--untracked-files=normal"):
        raise SystemExit("Release requires a clean committed checkout")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--offline", action="store_true", help="use cached Cargo dependencies only")
    args = parser.parse_args()
    check_clean()
    manifest = tomllib.loads((ROOT / "Cargo.toml").read_text())
    version = manifest["package"]["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+-dev\.\d+", version):
        raise SystemExit("Expected a development pre-release version")
    tag = "v" + version
    commit = output("git", "rev-parse", "HEAD")
    host = re.search(r"^host: (\S+)$", output("rustc", "-vV"), re.M).group(1)
    if platform.system() not in ("Darwin", "Linux"):
        raise SystemExit("Only native Unix development builds are supported by this script")
    dist = ROOT / "dist" / tag
    if dist.exists():
        raise SystemExit(f"Distribution already exists: {dist}")
    work = ROOT / "target" / "dev-release" / tag
    work.mkdir(parents=True, exist_ok=True)
    logs = work / "logs"
    logs.mkdir(exist_ok=True)
    offline = ["--offline"] if args.offline else []
    # Do not let inherited compiler settings silently alter the release profile.
    for name in os.environ:
        if name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET") or name.startswith("CARGO_PROFILE_RELEASE_"):
            raise SystemExit(f"Unset build override: {name}")
    cargo = ["cargo"]
    checks = [
        ("fmt", cargo + ["fmt", "--all", "--", "--check"]),
        ("clippy-core", cargo + ["clippy", "--locked"] + offline +
         ["--target-dir", str(work / "core"), "--no-default-features", "--all-targets", "--", "-D", "warnings"]),
        ("clippy-fixtures", cargo + ["clippy", "--locked"] + offline +
         ["--target-dir", str(work / "fixtures"), "--all-features", "--all-targets", "--", "-D", "warnings"]),
        ("clippy-production", cargo + ["clippy", "--locked"] + offline +
         ["--target-dir", str(work / "production"), "--no-default-features", "--features", FEATURES, "--all-targets", "--", "-D", "warnings"]),
        ("test-fixtures", cargo + ["test", "--release", "--locked"] + offline +
         ["--target-dir", str(work / "fixtures"), "--all-features", "--", "--test-threads=1"]),
        ("test-production", cargo + ["test", "--release", "--locked"] + offline +
         ["--target-dir", str(work / "production"), "--no-default-features", "--features", FEATURES, "--", "--test-threads=1"]),
        ("build-production", cargo + ["build", "--release", "--locked"] + offline +
         ["--target-dir", str(work / "production"), "--no-default-features", "--features", FEATURES]),
    ]
    completed = []
    for name, cmd in checks:
        print(f"RUN {name}", flush=True)
        with (logs / (name + ".log")).open("wb") as log:
            result = subprocess.run(cmd, cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
        if result.returncode:
            raise SystemExit(f"FAILED {name}; see {logs / (name + '.log')}")
        completed.append(name)
        print(f"PASS {name}", flush=True)
    check_clean()
    if output("git", "rev-parse", "HEAD") != commit:
        raise SystemExit("HEAD changed during build")
    binary = work / "production" / "release" / "ovvu"
    with tempfile.TemporaryDirectory(prefix="ovvu-release-smoke-") as tmp:
        env = dict(os.environ, HOME=tmp, OVVU_HOME=str(pathlib.Path(tmp) / "ovvu"))
        def run(*argv):
            return subprocess.run([str(binary), *argv], env=env, capture_output=True, text=True, timeout=10)
        v = run("--version")
        assert v.returncode == 0 and v.stdout.strip() == f"ovvu {version}"
        h = run("--help")
        assert h.returncode == 0 and "usage: ovvu" in h.stdout
        auth = run("auth", "list")
        assert auth.returncode == 0 and "chatgpt\tSign-in required" in auth.stdout
        assert not pathlib.Path(env["OVVU_HOME"]).exists()
        assert run("fixture-stdio").returncode != 0
    completed.append("isolated-cli-smoke")
    metadata = dict(version=version, tag=tag, source_commit=commit, host=host,
                    rustc=output("rustc", "-vV"), cargo=output("cargo", "--version"),
                    features=FEATURES.split(","), fixtures=False,
                    binary_bytes=binary.stat().st_size, binary_sha256=sha(binary),
                    gates=completed, qualification="offline development preview; no live provider or physical terminal acceptance")
    name = f"ovvu-{version}-{host}"
    # Stage only explicitly allowed files. Never package the checkout, home,
    # journals, auth profiles, logs, or historical development records.
    stage = work / "package" / name
    stage.mkdir(parents=True, exist_ok=True)
    shutil.copy2(binary, stage / "ovvu")
    for doc in ("README.md", "CHANGELOG.md", "docs/WORKFLOWS.md"):
        (stage / doc).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / doc, stage / doc)
    (stage / "BUILD.json").write_text(json.dumps(metadata, indent=2) + "\n")
    files = ("ovvu", "README.md", "CHANGELOG.md", "docs/WORKFLOWS.md", "BUILD.json")
    (stage / "SHA256SUMS").write_text("".join(f"{sha(stage / f)}  {f}\n" for f in files))
    dist.mkdir(parents=True, exist_ok=False)
    archive = dist / (name + ".tar.gz")
    with tarfile.open(archive, "w:gz") as tar:
        for f in (*files, "SHA256SUMS"):
            tar.add(stage / f, arcname=f"{name}/{f}", recursive=False)
    native_name = f"ovvu-{'macos' if platform.system() == 'Darwin' else 'linux'}-{host.split('-')[0]}"
    native = dist / native_name
    shutil.copy2(binary, native)
    (dist / "SHA256SUMS").write_text("".join(f"{sha(file)}  {file.name}\n" for file in (archive, native)))
    shutil.copy2(stage / "BUILD.json", dist / "BUILD.json")
    with tarfile.open(archive, "r:gz") as tar:
        assert sorted(tar.getnames()) == sorted(f"{name}/{f}" for f in (*files, "SHA256SUMS"))
        assert hashlib.sha256(tar.extractfile(f"{name}/ovvu").read()).hexdigest() == metadata["binary_sha256"]
    print("PACKAGE VERIFIED", archive, sha(archive), flush=True)
    print(json.dumps(metadata, indent=2), flush=True)


if __name__ == "__main__":
    main()
