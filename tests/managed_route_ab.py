"""Verify managed history transfer on a PTY and compare two Git revisions."""

import argparse
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import tarfile
import tempfile
import termios
import time

ROOT = Path(__file__).resolve().parents[1]
PARENT = "live_tui::tests::managed_route_offline_ab"
CHILD = "live_tui::tests::managed_route_child"
FEATURES = "chatgpt-plan,claude-api,self-update"
CASES = ("same", "approve", "deny", "resize")
HEADING = b"\x1b[0;1m"


def receipts(output):
    return [json.loads(line.removeprefix(b"route-ab "))
            for line in output.splitlines() if line.startswith(b"route-ab ")]


def invariant(row):
    # Resize can be noticed by the modal wait or at the final geometry check.
    # Those two kernel orderings have the same externally visible result.
    return {key: value for key, value in row.items() if key != "geometry_checks"}


def pty_case(binary, case, evidence):
    with tempfile.TemporaryDirectory(prefix="ovvu-live-") as directory:
        root = Path(directory)
        workspace = root / "workspace"
        destination = f"Send history to ChatGPT plan fixture-b / {workspace}/profiles/chatgpt"
        master, slave = pty.openpty()
        wire = bytearray()
        try:
            def resize(width):
                fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, width, 0, 0))

            resize(240)
            saved = termios.tcgetattr(slave)
            env = dict(os.environ, OVVU_HOME=str(workspace), OVVU_ROUTE_FIXTURE=case,
                       OVVU_ROUTE_PTY="1")
            with (evidence / f"pty-{case}.stderr").open("wb") as error, subprocess.Popen(
                [binary, "--ignored", "--exact", CHILD, "--nocapture"],
                stdin=slave, stdout=slave, stderr=error, env=env, start_new_session=True,
            ) as child:
                deadline = time.monotonic() + 10

                def read():
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        raise TimeoutError(f"{case}: terminal timeout")
                    if select.select([master], [], [], min(.05, remaining))[0]:
                        try:
                            chunk = os.read(master, 65536)
                        except OSError as exc:
                            if exc.errno == errno.EIO and child.poll() is not None:
                                return False
                            raise
                        wire.extend(chunk)
                        if len(wire) > 1024 * 1024:
                            raise RuntimeError(f"{case}: terminal output limit exceeded")
                        return bool(chunk)
                    return child.poll() is None

                def wait(markers, start=0):
                    while not all(marker in wire[start:] for marker in markers):
                        if not read():
                            raise RuntimeError(f"{case}: terminal quit before presenting {markers!r}")

                try:
                    wait((b"\x1b[?1049h", b"Auto transfer", destination.encode(),
                          HEADING + b"Cancel", b"Enter Select"))
                    if case != "deny":
                        start = len(wire)
                        os.write(master, b"\x1b[B")
                        wait((HEADING + destination.encode(),), start)
                    if case == "resize":
                        # Change the actual tty size before delivering Enter
                        # against the already displayed destination.
                        resize(239)
                    os.write(master, b"\r")
                    wait((b"\x1b[?1049l", b"route-ab "))
                    while read():
                        pass
                    if child.wait(timeout=1):
                        raise RuntimeError(f"{case}: child failed")
                    if termios.tcgetattr(slave) != saved:
                        raise RuntimeError(f"{case}: terminal attributes not restored")
                    if case != "approve" and b"History transfer not authorized" not in wire:
                        raise RuntimeError(f"{case}: missing refusal on screen")
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait()
        finally:
            (evidence / f"pty-{case}.ansi").write_bytes(wire)
            os.close(master)
            os.close(slave)
        rows = receipts(wire)
        expected = 1 if case == "approve" else 0
        if len(rows) != 1 or rows[0]["case"] != case or rows[0]["sent"] != expected:
            raise RuntimeError(f"{case}: missing or invalid transport receipt")
        return invariant(rows[0])


def pty_run(binary, evidence):
    return [pty_case(binary, case, evidence) for case in CASES[1:]]


def run_logged(command, cwd, evidence, *, env=None):
    with evidence.open("wb") as log:
        proc = subprocess.run(command, cwd=cwd, stdout=log, stderr=subprocess.STDOUT,
                              env=env, timeout=600)
    if proc.returncode:
        raise RuntimeError(f"{command[0]} failed ({proc.returncode}); see {evidence}")


def build_revision(revision, evidence, native):
    evidence.mkdir()
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"],
        cwd=ROOT, text=True,
    ).strip()
    source = evidence / "source"
    source.mkdir()
    archive = evidence / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, commit], cwd=ROOT, check=True)
    with tarfile.open(archive) as packed:
        packed.extractall(source, filter="data")
    archive.unlink()
    cargo_log = evidence / "cargo.jsonl"
    run_logged(
        ["cargo", "test", "--release", "--locked", "--offline", "--bin", "ovvu",
         "--no-run", "--features", FEATURES, "--target-dir", evidence / "target",
         "--message-format=json"],
        source, cargo_log,
    )
    binaries = []
    for line in cargo_log.read_text().splitlines():
        if line.startswith("{"):
            row = json.loads(line)
            if (row.get("reason") == "compiler-artifact" and row["target"]["name"] == "ovvu"
                    and "bin" in row["target"]["kind"] and row["profile"]["test"]
                    and row.get("executable")):
                binaries.append(Path(row["executable"]))
    if len(binaries) != 1:
        raise RuntimeError(f"expected one Cargo test executable; see {cargo_log}")
    binary = binaries[0]
    offline_log = evidence / "offline.log"
    env = os.environ.copy()
    for key in ("OVVU_ROUTE_FIXTURE", "OVVU_ROUTE_PTY"):
        env.pop(key, None)
    run_logged([binary, "--exact", PARENT, "--nocapture"], source, offline_log, env=env)
    offline = receipts(offline_log.read_bytes())
    if tuple(row["case"] for row in offline) != CASES:
        raise RuntimeError(f"missing offline scenarios; see {offline_log}")
    run_logged(["mdbook", "build"], source, evidence / "mdbook.log")
    return commit, offline, pty_run(binary, evidence) if native else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    pty_parser = sub.add_parser("pty", help="run the native scenarios on an existing test binary")
    pty_parser.add_argument("binary", type=Path)
    pty_parser.add_argument("--output", type=Path, required=True)
    compare = sub.add_parser("compare", help="build and compare two committed revisions")
    compare.add_argument("baseline")
    compare.add_argument("candidate")
    compare.add_argument("--baseline-offline-only", action="store_true",
                         help="allow a baseline from before native fixture support")
    compare.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    evidence = args.output.resolve()
    evidence.mkdir(parents=True)
    if args.command == "pty":
        result = {"native": pty_run(args.binary.resolve(), evidence)}
    else:
        a, off_a, native_a = build_revision(args.baseline, evidence / "A",
                                           not args.baseline_offline_only)
        b, off_b, native_b = build_revision(args.candidate, evidence / "B", True)
        if off_a != off_b:
            raise RuntimeError("offline A/B mismatch; inspect A/offline.log and B/offline.log")
        expected = [invariant(row) for row in off_a if row["case"] != "same"]
        if native_b != expected or (native_a is not None and native_a != native_b):
            raise RuntimeError("PTY payload or journal comparison failed")
        result = {"baseline": a, "candidate": b, "offline": off_b,
                  "native_A": native_a, "native_B": native_b, "mdbook": "pass"}
    (evidence / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
    print(f"PASS: {evidence / 'summary.json'}")


if __name__ == "__main__":
    main()
