"""Opt-in native launcher A/B: explicit offline TUI versus scripted no-arg
menu to the same editor. Synthetic empty journals only; no providers."""
import argparse
import fcntl
import hashlib
import json
import os
import pathlib
import pty
import select
import signal
import statistics
import struct
import tempfile
import termios
import time

from native_idle_macos import Frame, WIDTH, HEIGHT


def sample(exe, launcher, reopen):
    with tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        journal = root / "j.bin"
        if reopen:
            journal.write_bytes(b"LOGVYR\x01\0")
        master, slave = pty.openpty()
        pid = None
        reaped = False
        wire = bytearray()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", HEIGHT, WIDTH, 0, 0))
            before = termios.tcgetattr(slave)
            env = {"HOME": td, "PATH": "/usr/bin:/bin", "TMPDIR": td,
                   "TERM": "xterm-256color", "LANG": "en_US.UTF-8"}
            args = [str(exe)] if launcher else [str(exe), "tui", str(journal)]
            if reopen and not launcher:
                args.append("--open")
            with (root / "err").open("wb") as err:
                actions = [(os.POSIX_SPAWN_DUP2, slave, 0),
                           (os.POSIX_SPAWN_DUP2, slave, 1),
                           (os.POSIX_SPAWN_DUP2, err.fileno(), 2),
                           (os.POSIX_SPAWN_CLOSE, master),
                           (os.POSIX_SPAWN_CLOSE, slave)]
                start = time.perf_counter_ns()
                pid = os.posix_spawn(str(exe), args, env, file_actions=actions)
                deadline = time.monotonic() + 8

                def wait(markers, offset=0):
                    if isinstance(markers, bytes):
                        markers = (markers,)
                    while not any(m in wire[offset:] for m in markers):
                        remaining = deadline - time.monotonic()
                        assert remaining > 0 and select.select([master], [], [], remaining)[0], (
                            "terminal timeout", bytes(wire[-500:]), (root / "err").read_text())
                        chunk = os.read(master, 65536)
                        assert chunk
                        wire.extend(chunk)
                        assert len(wire) < 1024 * 1024
                    return time.perf_counter_ns()

                menu_ready = None
                if launcher:
                    menu_ready = wait(b"Provider number")
                    os.write(master, b"1\n")
                    wait(b"Session: 1 New")
                    os.write(master, b"2\n" if reopen else b"1\n")
                    wait(b"Journal path")
                    os.write(master, os.fsencode(journal) + b"\n")

                wait(b"\x1b[?1049h")
                raw_start = wire.index(b"\x1b[?1049h")
                footer = wait((b"^P Help", b"Ctrl+P Help"), raw_start)
                os.write(master, b"z")
                ready = wait(b"\x1b[37;7H\x1b[0;90mz", raw_start)
                wait(b"\x1b[0m", wire.index(b"\x1b[37;7H\x1b[0;90mz", raw_start))
                frame = Frame()
                frame.feed(bytes(wire[raw_start:]))
                assert frame.line(36).strip() == "❯ z"
                assert "Help" in frame.line(39)
                tail = len(wire)
                os.write(master, b"\x11")
                wait(b"\x1b[?1049l", tail)
                if launcher:
                    wait(b"Provider number", tail)
                    os.write(master, b"q\n")
                while True:
                    got, status, usage = os.wait4(pid, os.WNOHANG)
                    if got:
                        reaped = True
                        break
                    assert time.monotonic() < deadline, "quit timeout"
                    if select.select([master], [], [], .01)[0]:
                        wire.extend(os.read(master, 65536))
                assert os.waitstatus_to_exitcode(status) == 0, (root / "err").read_text()
                assert termios.tcgetattr(slave) == before, "terminal attributes not restored"
                assert journal.read_bytes() == b"LOGVYR\x01\0"
                return dict(menu_ms=None if menu_ready is None else (menu_ready-start)/1e6,
                            footer_ms=(footer-start)/1e6, key_ms=(ready-start)/1e6,
                            cpu_ms=1000*(usage.ru_utime+usage.ru_stime),
                            maxrss_native=usage.ru_maxrss,
                            frame=[frame.line(i) for i in range(HEIGHT)])
        finally:
            if pid is not None and not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)
            os.close(master)
            os.close(slave)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=pathlib.Path)
    parser.add_argument("--rounds", type=int, default=11)
    parser.add_argument("--output", type=pathlib.Path, required=True)
    args = parser.parse_args()
    exe = args.binary.resolve()
    digest = hashlib.sha256(exe.read_bytes()).hexdigest()
    result = dict(sha256=digest, bytes=exe.stat().st_size, rows=[], summary={})
    try:
        master, slave = pty.openpty()
    except OSError as e:
        result.update(status="BLOCKED_PTY", reason=str(e))
        args.output.write_text(json.dumps(result, indent=2))
        print(json.dumps(result))
        raise SystemExit(2)
    else:
        os.close(master)
        os.close(slave)
    for reopen in (False, True):
        for i in range(args.rounds):
            pair = {}
            for launcher in (bool(i % 2), not bool(i % 2)):
                row = sample(exe, launcher, reopen)
                pair[launcher] = row.pop("frame")
                row.update(launcher=launcher, reopen=reopen, round=i)
                result["rows"].append(row)
            assert pair[False] == pair[True], "editor frame changed"
        for launcher in (False, True):
            rows = [r for r in result["rows"] if r["launcher"] == launcher and r["reopen"] == reopen]
            result["summary"][f"{'open' if reopen else 'new'}-{'menu' if launcher else 'direct'}"] = {
                k: statistics.median(r[k] for r in rows) for k in ("footer_ms", "key_ms", "cpu_ms", "maxrss_native")
            }
    assert hashlib.sha256(exe.read_bytes()).hexdigest() == digest
    result.update(status="PASS", rss_unit="bytes on macOS, KiB on Linux")
    args.output.write_text(json.dumps(result, indent=2))
    print(json.dumps(result["summary"], indent=2))


if __name__ == "__main__":
    main()
