"""macOS native PTY idle benchmark: empty or completed synthetic workloads.
No credentials, live provider, or arbitrary tool execution.
Only the fixed ovvu mock.echo fixture receives automated approvals.
CPU and wakeup counters are deltas via Apple's RUSAGE_INFO_V0 ABI.
"""
import argparse
import codecs
import ctypes
import re
import fcntl
import hashlib
import json
import os
import pathlib
import pty
import select
import signal
import struct
import subprocess
import tempfile
import termios
import time

from local_resources import journal, tree_rss

WIDTH, HEIGHT = 120, 40
ACTION = b'mock.echo: {"text":"hello"}'
RESULT = b'{"content":[{"text":"hello","type":"text"}]}'
KINDS = (4, 5, 11, 12, 14, 5, 7)


class Usage(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [
        (name, ctypes.c_uint64) for name in (
            "user_ns", "system_ns", "pkg_idle_wkups", "interrupt_wkups",
            "pageins", "wired", "resident", "footprint", "start_abstime", "exit_abstime")]


def sample(pid):
    lib = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
    get = lib.proc_pid_rusage
    get.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_void_p]
    get.restype = ctypes.c_int
    usage = Usage()
    if get(pid, 0, ctypes.byref(usage)) != 0:
        n = ctypes.get_errno()
        raise OSError(n, os.strerror(n))
    return usage


def metrics(a, b, elapsed):
    return dict(elapsed_s=elapsed / 1e9,
                idle_cpu_ms=((b.user_ns-a.user_ns)+(b.system_ns-a.system_ns))/1e6,
                pkg_idle_wkups=b.pkg_idle_wkups-a.pkg_idle_wkups,
                interrupt_wkups=b.interrupt_wkups-a.interrupt_wkups,
                resident_before_bytes=a.resident, resident_after_bytes=b.resident,
                footprint_before_bytes=a.footprint, footprint_after_bytes=b.footprint)


def frames(path):
    record = journal(path)
    if record is None:
        return [], b""
    _, data = record
    events = []
    off = 8
    while off < len(data):
        n, kind = struct.unpack_from("<IH", data, off)
        text = data[off+28:off+28+n]
        text.decode("utf-8")
        events.append((kind, text))
        off += 32+n
    return events, data


class Frame:
    """Decode the fixed renderer's cursor-addressed diff, not arbitrary VT."""
    CSI = re.compile(r"\x1b\[([0-9;?]*)([A-Za-z])")

    def __init__(self):
        self.cells = [[" "]*WIDTH for _ in range(HEIGHT)]
        self.row = self.col = 0
        self.pending = ""
        self.decoder = codecs.getincrementaldecoder("utf-8")()

    def feed(self, data):
        s = self.pending + self.decoder.decode(data)
        i = 0
        while i < len(s):
            c = s[i]
            if c == "\x1b":
                match = self.CSI.match(s,i)
                if not match:
                    # Only a split CSI may be deferred. Unknown commands fail.
                    if re.fullmatch(r"\x1b(?:\[[0-9;?]*)?",s[i:]):
                        break
                    raise RuntimeError(f"unsupported renderer escape: {s[i:i+50]!r}")
                args, op = match.groups()
                if op == "H":
                    r,col = (args or "1;1").split(";")
                    self.row,self.col = int(r or "1")-1,int(col or "1")-1
                elif op == "J" and args in ("2",""):
                    self.cells = [[" "]*WIDTH for _ in range(HEIGHT)]
                elif op not in ("m","h","l"):
                    raise RuntimeError(f"unsupported renderer CSI: {match.group()!r}")
                i = match.end()
                continue
            if not (32 <= ord(c) <= 126 or c == "❯"):
                raise RuntimeError(f"unsupported fixture glyph: {c!r}")
            if not (0 <= self.row < HEIGHT and 0 <= self.col < WIDTH):
                raise RuntimeError("renderer cursor outside fixture geometry")
            self.cells[self.row][self.col] = c
            self.col += 1
            i += 1
        self.pending = s[i:]

    def line(self, row):
        return "".join(self.cells[row]).rstrip()


class Wire:
    """Drain output during work, never during the measured idle interval."""
    def __init__(self, fd):
        self.fd = fd
        self.total = 0
        self.frame = Frame()

    def read(self, timeout):
        if not select.select([self.fd], [], [], max(0, timeout))[0]:
            return b""
        data = os.read(self.fd, 65536)
        if not data:
            raise RuntimeError("unexpected terminal EOF")
        self.total += len(data)
        self.frame.feed(data)
        return data

    def until(self, condition, timeout=15):
        deadline = time.monotonic() + timeout
        output = bytearray()
        while not condition(output):
            remaining = deadline-time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"workload/terminal readiness: {bytes(output[-300:])!r}")
            output.extend(self.read(min(.02, remaining)))
            if len(output) > 1024*1024:
                raise RuntimeError("unexpected fixture output volume")
        return output

    def quiet(self, timeout=10):
        deadline = time.monotonic()+timeout
        while self.read(.1):
            if time.monotonic() >= deadline:
                raise RuntimeError("terminal did not become quiet")


def drive_workload(path, send, wire, turns):
    wire.until(lambda output: b"Commands" in output)
    wire.quiet()
    completed = []
    for i in range(turns):
        send(b"check\r")

        def requested(output):
            events, _ = frames(path)
            if len(events) < len(completed)+3:
                return False
            if (events[:len(completed)] != completed
                    or tuple(k for k, _ in events[len(completed):]) != KINDS[:3]
                    or events[-1] != (11, ACTION)):
                raise RuntimeError(f"unexpected pending fixture action on turn {i+1}")
            # Only the fixed synthetic action, once, on a rendered permission.
            return (wire.frame.line(36) == "Approve tool once?"
                    and wire.frame.line(37) == ACTION.decode("ascii")
                    and "y Allow n Deny" in wire.frame.line(39))

        wire.until(requested)
        send(b"y")

        def done(_output):
            events, _ = frames(path)
            if len(events) < len(completed)+len(KINDS):
                return False
            tail = events[len(completed):]
            if (events[:len(completed)] != completed
                    or tuple(k for k, _ in tail) != KINDS
                    or tail[0] != (4, b"check")
                    or tail[2] != (11, ACTION)
                    or tail[4] != (14, RESULT)):
                raise RuntimeError(f"invalid completed fixture turn {i+1}")
            completed.extend(tail)
            return True

        wire.until(done)
        wire.quiet()
    events, data = frames(path)
    if events != completed or path.read_bytes() != data:
        raise RuntimeError("workload journal mismatch")
    return data


def environment(tmp):
    return {"HOME":tmp, "PATH":"/usr/bin:/bin", "TERM":"xterm-256color",
            "LANG":"en_US.UTF-8", "TMPDIR":tmp}


def verify_pipe(binary, turns, physical):
    """Check the workload driver in restricted environments. NOT idle data."""
    with tempfile.TemporaryDirectory(prefix="ovvu-idle-driver-") as tmp:
        path = pathlib.Path(tmp)/"idle.bin"
        mode = "tui-keys-fixture" if physical else "tui-keys"
        with subprocess.Popen([str(binary), mode, str(path), str(WIDTH), str(HEIGHT)],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, env=environment(tmp)) as child:
            try:
                def send(data):
                    child.stdin.write(data)
                    child.stdin.flush()
                wire = Wire(child.stdout.fileno())
                data = drive_workload(path, send, wire, turns)
                send(b"\x11")
                child.stdin.close()
                if child.wait(timeout=10) != 0 or path.read_bytes() != data:
                    raise RuntimeError("workload verification failed at shutdown")
                return dict(verification="pipe driver only", turns=turns,
                            tool_calls=turns, physical=physical,
                            journal_bytes=len(data), journal_sha256=hashlib.sha256(data).hexdigest())
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait()


def run(binary, seconds, turns=0, physical=False, settle_seconds=0):
    with tempfile.TemporaryDirectory(prefix="ovvu-native-idle-") as tmp:
        path = pathlib.Path(tmp)/"idle.bin"
        master, slave = pty.openpty()
        pid = None
        reaped = False
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", HEIGHT,WIDTH,0,0))
            actions = [(os.POSIX_SPAWN_DUP2, slave, fd) for fd in (0,1,2)]
            actions += [(os.POSIX_SPAWN_CLOSE,master),(os.POSIX_SPAWN_CLOSE,slave)]
            mode = "tui-fixture" if physical else "tui"
            pid = os.posix_spawn(str(binary),[str(binary),mode,str(path)],
                                 environment(tmp),file_actions=actions)
            os.close(slave)
            slave = -1
            wire = Wire(master)
            def send(data):
                while data:
                    n = os.write(master,data)
                    data = data[n:]
            data = drive_workload(path, send, wire, turns)
            # The post-workload settle interval is separately measured, not
            # erased from the result. Physical idle cache TTL is 30 seconds.
            tree_initial = tree_rss(pid)
            settle = None
            if settle_seconds:
                start = time.monotonic_ns()
                a = sample(pid)
                time.sleep(settle_seconds)
                b = sample(pid)
                settle = metrics(a,b,time.monotonic_ns()-start)
                settle["ansi_bytes"] = 0
                while select.select([master],[],[],0)[0]:
                    settle["ansi_bytes"] += len(wire.read(0))
                if path.read_bytes() != data:
                    raise RuntimeError("settling mutated journal")
            tree_before = tree_rss(pid)
            if tree_before[1] != 1:
                raise RuntimeError("descendants remain at steady-idle boundary")
            a = sample(pid)
            start = time.monotonic_ns()
            time.sleep(seconds)
            b = sample(pid)
            elapsed = time.monotonic_ns()-start
            tree_after = tree_rss(pid)
            if tree_after[1] != 1:
                raise RuntimeError("descendants remain after steady-idle interval")
            if select.select([master],[],[],0)[0]:
                raise RuntimeError("unexpected idle terminal output or exit")
            if path.read_bytes()!=data:
                raise RuntimeError("idle mutated journal")
            send(b"\x11")
            deadline = time.monotonic()+10
            while True:
                got,status,ru = os.wait4(pid,os.WNOHANG)
                if got:
                    reaped = True
                    break
                if time.monotonic()>deadline:
                    raise TimeoutError("quit")
                time.sleep(.005)
            if os.waitstatus_to_exitcode(status)!=0:
                raise RuntimeError("nonzero exit")
            if path.read_bytes()!=data:
                raise RuntimeError("shutdown mutated journal")
            return dict(binary=str(binary),sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                        turns=turns,tool_calls=turns,physical=physical,
                        settle=settle,tree_after_task=dict(rss_bytes=tree_initial[0],processes=tree_initial[1]),
                        tree_before_idle=dict(rss_bytes=tree_before[0],processes=tree_before[1]),
                        tree_after_idle=dict(rss_bytes=tree_after[0],processes=tree_after[1]),
                        **metrics(a,b,elapsed),idle_ansi_bytes=0,journal_bytes=len(data),
                        journal_sha256=hashlib.sha256(data).hexdigest(),
                        lifetime_cpu_ms=(ru.ru_utime+ru.ru_stime)*1000)
        finally:
            os.close(master)
            if slave>=0:
                os.close(slave)
            if pid is not None and not reaped:
                try:
                    os.kill(pid,signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid,0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries",nargs="+",type=pathlib.Path)
    parser.add_argument("--seconds",type=int,default=300)
    parser.add_argument("--turns",type=int,default=0)
    parser.add_argument("--physical",action="store_true",help="fixed physical MCP echo fixture")
    parser.add_argument("--settle-seconds",type=int,default=None)
    parser.add_argument("--verify-pipe",action="store_true",help="verify workload driver only; no idle measurement")
    args = parser.parse_args()
    if os.uname().sysname!="Darwin":
        parser.error("macOS required")
    if args.seconds<1 or args.turns<0 or args.turns>64:
        parser.error("positive idle interval and 0–64 turns required")
    settle = args.settle_seconds if args.settle_seconds is not None else (35 if args.physical else 0)
    if settle < 0:
        parser.error("nonnegative settling interval required")
    expected = None
    for binary in args.binaries:
        if args.verify_pipe:
            row = verify_pipe(binary.resolve(),args.turns,args.physical)
        else:
            row = run(binary.resolve(),args.seconds,args.turns,args.physical,settle)
        digest = row["journal_sha256"]
        if expected is not None and digest != expected:
            raise RuntimeError("A/B journals differ")
        expected = digest
        print(json.dumps(row),flush=True)


if __name__=="__main__":
    main()
