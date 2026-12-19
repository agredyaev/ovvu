"""Compare two OVVU CLI binaries on identical local, synthetic input."""

import argparse
from pathlib import Path
import subprocess
import tempfile


def run(binary, cwd, args, data=b""):
    result = subprocess.run(
        [binary, *args], cwd=cwd, input=data, capture_output=True, timeout=15
    )
    return result.returncode, result.stdout, result.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("--fixtures", action="store_true")
    args = parser.parse_args()
    binaries = [args.baseline.resolve(), args.candidate.resolve()]
    with tempfile.TemporaryDirectory(prefix="ovvu-source-layout-") as directory:
        root = Path(directory)
        arms = [root / "A", root / "B"]
        for arm in arms:
            arm.mkdir()
        journal = "fixture.journal"
        seed = [(["init", journal], b""),
                (["append", journal, "user"], "Синтетический вопрос\n".encode()),
                (["append", journal, "assistant"], b"# Reply\n**Synthetic** answer\n")]
        for command, data in seed:
            code, _, error = run(binaries[0], arms[0], command, data)
            if code:
                raise RuntimeError(f"seeding {command[0]} failed: {error!r}")
        original = (arms[0] / journal).read_bytes()
        (arms[1] / journal).write_bytes(original)

        cases = [
            (["--help"], b"", 0),
            (["--version"], b"", 0),
            (["read", journal], b"", 0),
            (["search", journal, "Synthetic"], b"", 0),
            (["frame", journal, "32", "10"], b"", 0),
            (["frame", journal, "120", "40"], b"", 0),
        ]
        if args.fixtures:
            cases += [
                (["tui-keys", journal, "80", "24", "--open"], b"draft\x11", 0),
                (["tui-edit", journal, "80", "24", "--open"], b"quit\n", 0),
            ]
        for command, data, expected in cases:
            a, b = [run(binary, arm, command, data)
                    for binary, arm in zip(binaries, arms)]
            if a != b or a[0] != expected:
                raise RuntimeError(f"{command}: A/B mismatch or unexpected exit: {a!r}, {b!r}")
            if any((arm / journal).read_bytes() != original for arm in arms):
                raise RuntimeError(f"{command}: changed committed journal")
        print(f"{len(cases)} cases: exit, stdout, stderr and journal match")


if __name__ == "__main__":
    main()
