"""Matched native macOS startup: frozen ovvu vs native fx.

Same 120x40 PTY, isolated HOME/workspace, no prompts submitted, no real
credentials, no auto-upgrade, loopback-only configured mock endpoint. The
endpoint is a tripwire: any attempted model connection invalidates the run.
No network sandbox claim. Startup measures posix_spawn -> first visible
typed probe in terminal output (as upstream raw-output oracle); no echo from
canonical tty. Separate second-key challenge and ovvu frame oracle. Neither
termination nor diagnostic sampling is in measured readiness interval.
"""
import argparse
import fcntl
import hashlib
import json
import os
import pathlib
import pty
import re
import select
import signal
import socket
import statistics
import struct
import subprocess
import tempfile
import termios
import time

from native_idle_macos import Frame, WIDTH, HEIGHT, sample as usage

# Strip complete VT control strings, including split OSC/DCS. Keep a pending
# incomplete escape; probe bytes inside escape arguments never count.
CONTROL = re.compile(rb"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[PX^_][^\x1b]*\x1b\\|[ -/]*[0-~])")
QUERIES = {
    b"\x1b[5n": b"\x1b[0n",
    b"\x1b[?996n": b"\x1b[?997;1n",
    b"\x1b[c": b"\x1b[?1;2c",
    b"\x1b[0c": b"\x1b[?1;2c",
    b"\x1b[>c": b"\x1b[>0;0;0c",
    b"\x1b[>0c": b"\x1b[>0;0;0c",
    b"\x1b[?u": b"\x1b[?0u",
    b"\x1b[18t": b"\x1b[8;40;120t",
    b"\x1b[14t": b"\x1b[4;0;0t",
}
for code, color in [(b"10", b"d4d4/d4d4/d4d4"), (b"11", b"1e1e/1e1e/1e1e")]:
    for end in (b"\x07", b"\x1b\\"):
        QUERIES[b"\x1b]"+code+b";?"+end] = b"\x1b]"+code+b";rgb:"+color+end

class Visible:
    def __init__(self):
        self.pending = b""
        self.text = bytearray()
        self.queries = []
        self.replies = []
        self.row = self.col = 1
        self.saved_cursor = (1, 1)
    def plain(self, data):
        self.text.extend(data)
        # Exact ASCII cursor positions during initial terminal negotiation.
        # Non-ASCII screen width after initial paint is not a full VT model;
        # fx's observed CPR probes explicitly set columns before querying.
        for ch in data:
            if ch == 13:
                self.col = 1
            elif ch == 10:
                self.row = min(HEIGHT, self.row+1)
            elif ch == 8:
                self.col = max(1,self.col-1)
            elif 32 <= ch < 127:
                self.col = min(WIDTH,self.col+1)
    def control(self, control, reply):
        if control == b"\x1b7":
            self.saved_cursor = (self.row, self.col)
        elif control == b"\x1b8":
            self.row,self.col = self.saved_cursor
        m = re.fullmatch(rb"\x1b\[([0-9;]*)([HfGdABCD])",control)
        if m:
            args, op = m.groups()
            values = [int(x or b"1") or 1 for x in args.split(b";")]
            n = values[0]
            if op in (b"H",b"f"):
                self.row,self.col = n,values[1] if len(values)>1 else 1
            elif op == b"G": self.col=n
            elif op == b"d": self.row=n
            elif op == b"A": self.row-=n
            elif op == b"B": self.row+=n
            elif op == b"C": self.col+=n
            elif op == b"D": self.col-=n
            self.row=max(1,min(HEIGHT,self.row))
            self.col=max(1,min(WIDTH,self.col))
        response=QUERIES.get(control)
        if control in (b"\x1b[6n",b"\x1b[?6n"):
            private="?" if control == b"\x1b[?6n" else ""
            response=f"\x1b[{private}{self.row};{self.col}R".encode()
        if response is not None:
            self.queries.append(control.hex())
            self.replies.append(response.hex())
            reply(response)
    def feed(self, data, reply=lambda _: None):
        buf = self.pending + data
        i = 0
        while i < len(buf):
            pos = buf.find(b"\x1b", i)
            if pos < 0:
                self.plain(buf[i:])
                i = len(buf)
                break
            self.plain(buf[i:pos])
            m = CONTROL.match(buf, pos)
            # Do not let the generic ESC branch consume incomplete strings.
            if pos+1 >= len(buf) or (buf[pos+1:pos+2] in b"[]PX^_" and
                (m is None or m.end() <= pos+2)):
                i = pos
                break
            if m is None:
                raise RuntimeError(f"unrecognized escape prefix: {buf[pos:pos+32]!r}")
            control = m.group()
            self.control(control,reply)
            i = m.end()
        self.pending = buf[i:]
        if len(self.pending) > 65536 or len(self.text) > 1048576:
            raise RuntimeError("terminal output exceeds probe budget")

def editor_painted(name, visible, wire):
    if name == "ovvu":
        return b"Ctrl+P Commands" in visible.text
    # Empty fx editor draws only U+2503, with no trailing space.
    # Require the selected model footer and a completed synchronized frame.
    begin = wire.rfind(b"\x1b[?2026h")
    return (begin >= 0
            and b"ask \xc2\xb7 mock-model" in visible.text
            and b"\xe2\x94\x83" in visible.text
            and b"\x1b[?2026l" in wire[begin:])

def raw_ready(fd):
    flags = termios.tcgetattr(fd)[3]
    return not (flags & (termios.ICANON | termios.ECHO))

def configure(home, endpoint):
    directory = home/".fx"
    directory.mkdir(mode=0o700)
    cfg = {
        "provider": "mock",
        "models": {"mock": "mock-model"},
        "providers": {"mock": {
            "protocol": "openai-chat-completions",
            "base_url": endpoint+"/v1",
            "auth": {"type": "bearer", "env": "MOCK_KEY"},
            "model_metadata": {"mock-model": {
                "context_window": 131072, "max_output_tokens": 4096,
                "supports_tool_use": True}},
        }},
        "permission_mode": "ask",
        "auto_upgrade": False,
    }
    settings = directory/"settings.json"
    settings.write_text(json.dumps(cfg))
    settings.chmod(0o600)

def environment(home, tmp):
    return {"HOME": str(home), "PATH": "/usr/bin:/bin",
            "TMPDIR": str(tmp), "TERM": "xterm-256color",
            "LANG": "en_US.UTF-8", "MOCK_KEY": "offline-fixture-not-a-secret"}

def tripwire(listener):
    if select.select([listener], [], [], 0)[0]:
        conn, _ = listener.accept()
        conn.close()
        raise RuntimeError("unexpected connection to offline model endpoint")

def run_one(name, exe, round_no, output_dir, listener, endpoint):
    with tempfile.TemporaryDirectory(prefix="peer-startup-") as td:
        root = pathlib.Path(td)
        home, workspace, tmp = [root/x for x in ("home", "workspace", "tmp")]
        for d in (home, workspace, tmp):
            d.mkdir(mode=0o700)
        configure(home, endpoint)
        journal = workspace/"journal.bin"
        args = ([str(exe), "tui-fixture", str(journal)] if name == "ovvu"
                else [str(exe), "--provider", "mock", "--model", "mock-model", "--ask"])
        env = environment(home, tmp)
        master, slave = pty.openpty()
        pid = None
        reaped = False
        wire = bytearray()
        visible = Visible()
        proof = {}
        # Upstream Q probe; Q and Z must not be in untyped output. If either
        # collides, fail rather than subtracting unrelated output.
        key, challenge = b"Q", b"Z"
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", HEIGHT, WIDTH, 0, 0))
            with (root/"stderr").open("wb") as err:
                actions = [(os.POSIX_SPAWN_DUP2, slave, fd) for fd in (0, 1)]
                actions += [(os.POSIX_SPAWN_DUP2, err.fileno(), 2),
                            (os.POSIX_SPAWN_CLOSE, master), (os.POSIX_SPAWN_CLOSE, slave)]
                cwd = os.getcwd()
                try:
                    os.chdir(workspace)
                    start = time.perf_counter_ns()
                    # Isolate the child from the real user's controlling tty.
                    pid = os.posix_spawn(str(exe), args, env, file_actions=actions, setsid=True)
                finally:
                    os.chdir(cwd)
                first, raw_time, ready, frame_time = None, None, None, None
                keys = []
                first_input = None
                deadline = time.monotonic()+10
                def reply(data):
                    os.write(master, data)
                def receive(timeout):
                    nonlocal first
                    tripwire(listener)
                    if not select.select([master], [], [], timeout)[0]:
                        return None
                    data = os.read(master, 65536)
                    observed = time.perf_counter_ns()
                    if not data:
                        raise RuntimeError("PTY EOF")
                    if first is None:
                        first = observed
                    wire.extend(data)
                    if len(wire) > 1048576:
                        raise RuntimeError("wire exceeds probe budget")
                    visible.feed(data, reply)
                    return observed
                while time.monotonic() < deadline:
                    observed = receive(0)
                    raw = raw_ready(slave)
                    now = time.perf_counter_ns()
                    if raw and raw_time is None:
                        raw_time = now
                    if not keys and (key in visible.text or challenge in visible.text):
                        raise RuntimeError("probe collision before input")
                    if keys and key in visible.text:
                        if not raw:
                            raise RuntimeError("probe observed while tty echo enabled")
                        ready = observed
                        if ready is None:
                            raise RuntimeError("probe timestamp missing")
                        break
                    # Both agents get exactly one key after the first actual
                    # editor frame. Do not mix typed keys with terminal replies.
                    # fx's synchronized frame ends in mode reset; require its
                    # configured model footer and visible editor glyph.
                    painted = editor_painted(name, visible, wire)
                    if raw and painted and not keys:
                        frame_time=observed if observed is not None else now
                        os.write(master,key)
                        keys.append(now)
                        first_input=now
                    if observed is None:
                        select.select([master],[],[],0.0005)
                if ready is None:
                    raise RuntimeError(f"startup timeout: key_sent={len(keys)}, "
                                       f"raw={raw_ready(slave)}, "
                                       f"editor_painted={editor_painted(name,visible,wire)}, "
                                       f"first_byte_ms={None if first is None else (first-start)/1e6}, "
                                       f"input_ms={None if first_input is None else (first_input-start)/1e6}, "
                                       f"queries={visible.queries}, replies={visible.replies}, "
                                       f"visible_tail={bytes(visible.text[-300:])!r}")
                ready_bytes = len(wire)
                u = usage(pid)
                # Independent challenge outside timed interval. No Enter and
                # no model request, so even a false raw echo cannot submit.
                proof["initial_probe_count"] = len(keys)
                proof["initial_visible_tail"] = bytes(visible.text[-1200:]).decode("utf-8","replace")
                if challenge in visible.text:
                    raise RuntimeError("second probe collision")
                # Allow first input burst to finish before the challenge.
                quiet_until = time.monotonic()+0.06
                while time.monotonic()<quiet_until:
                    receive(min(0.005,max(0,quiet_until-time.monotonic())))
                if challenge in visible.text or not raw_ready(slave):
                    raise RuntimeError("second probe precondition")
                offset=len(visible.text)
                os.write(master,challenge)
                until=time.monotonic()+3
                while challenge not in visible.text[offset:] and time.monotonic()<until:
                    receive(0.01)
                if challenge not in visible.text[offset:] or not raw_ready(slave):
                    raise RuntimeError("second probe not rendered")
                proof["challenge_visible_tail"] = bytes(visible.text[-1200:]).decode("utf-8","replace")
                if name=="ovvu":
                    f=Frame()
                    f.feed(wire)
                    assert f.line(36).strip()=="❯ QZ",f.line(36)
                    assert "Commands" in f.line(39)
                    assert journal.read_bytes()==b"LOGVYR\x01\0"
                tripwire(listener)
                # Startup-only metric: symmetric termination, not a quit
                # benchmark. No Ctrl+C/Enter/prompt, no clean-close claim.
                os.killpg(pid,signal.SIGTERM)
                until=time.monotonic()+3
                while True:
                    got,status,ru=os.wait4(pid,os.WNOHANG)
                    if got:
                        reaped=True
                        break
                    if time.monotonic()>until:
                        raise RuntimeError("cleanup timeout")
                    if select.select([master],[],[],0.005)[0]:
                        try: os.read(master,65536)
                        except OSError: pass
                if round_no==0:
                    (output_dir/(name+"-pilot.ansi")).write_bytes(wire)
                    (output_dir/(name+"-pilot-proof.json")).write_text(json.dumps(proof,indent=2,ensure_ascii=False))
                return dict(agent=name,round=round_no,key_echo_ms=(ready-start)/1e6,
                    first_byte_ms=(first-start)/1e6,raw_ms=(raw_time-start)/1e6,
                    input_ms=(first_input-start)/1e6,editor_frame_ms=(frame_time-start)/1e6,probe_keys=len(keys),
                    ansi_bytes=ready_bytes,root_cpu_at_ready_ms=(u.user_ns+u.system_ns)/1e6,
                    root_rss_at_ready_bytes=u.resident,root_footprint_at_ready_bytes=u.footprint,
                    peak_root_rss_bytes=ru.ru_maxrss,termination_status=os.waitstatus_to_exitcode(status),
                    terminal_queries=visible.queries,terminal_replies=visible.replies)
        except Exception as e:
            (output_dir/(name+"-failure.ansi")).write_bytes(wire)
            (output_dir/(name+"-failure.txt")).write_text(str(e)+"\n"+(root/"stderr").read_text(errors="replace") if (root/"stderr").exists() else str(e))
            raise
        finally:
            os.close(master)
            os.close(slave)
            if pid is not None and not reaped:
                try: os.killpg(pid,signal.SIGKILL)
                except ProcessLookupError: pass
                os.waitpid(pid,0)

def summarize(rows, names):
    out={}
    for name in names:
        g=[r for r in rows if r["agent"]==name and r["round"]>1]
        assert g
        out[name]={}
        for k in ("key_echo_ms","first_byte_ms","raw_ms","input_ms","editor_frame_ms","ansi_bytes",
                  "root_cpu_at_ready_ms","root_rss_at_ready_bytes","root_footprint_at_ready_bytes",
                  "peak_root_rss_bytes","probe_keys"):
            v=[r[k] for r in g]
            out[name][k]=dict(p50=statistics.median(v),min=min(v),max=max(v))
            if len(v)>1:
                q=statistics.quantiles(v,n=100,method="inclusive")
                out[name][k].update(p90=q[89],p99=q[98])
    return out

def self_test():
    v=Visible()
    replies=[]
    for data in [b"abc\x1b[",b"31mQ\x1b]0;not",b"Z\x07\x1b[6n",b"\x1b[0m"]:
        v.feed(data,replies.append)
    assert v.text==b"abcQ",v.text
    assert replies==[b"\x1b[1;5R"]
    assert not v.pending
    v=Visible()
    for data in [b"\x1b",b"]11;?",b"\x1b",b"\\",b"draft"]:
        v.feed(data,replies.append)
    assert v.text==b"draft"
    assert replies[-1]==QUERIES[b"\x1b]11;?\x1b\\"]
    v=Visible()
    replies=[]
    for data in [b"\x1b7\x1b[1G\x1b[6n", b"\x1b[2G\x1b[6n\x1b8",
                 b"\x1b[?996",b"n"]:
        v.feed(data,replies.append)
    assert replies==[b"\x1b[1;1R",b"\x1b[1;2R",b"\x1b[?997;1n"],replies
    # Regression: real fx empty composer has a styled border with no space.
    raw = (b"\x1b[?2026h\x1b[3;1H\x1b[38;5;255m\xe2\x94\x83"
           b"\x1b[0m\x1b[5;1Hask \xc2\xb7 mock-model\x1b[?2026l")
    for n in (1,2,3,7,17,65536):
        v=Visible()
        wire=bytearray()
        for i in range(0,len(raw),n):
            part=raw[i:i+n]
            wire.extend(part)
            v.feed(part)
            if len(wire)<len(raw):
                assert not editor_painted("fx",v,wire)
        assert editor_painted("fx",v,wire)
    print("visible-output + cursor/theme replies + empty fx editor self-test PASS")

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ovvu",type=pathlib.Path)
    parser.add_argument("--fx",type=pathlib.Path)
    parser.add_argument("--rounds",type=int,default=100)
    parser.add_argument("--output",type=pathlib.Path)
    parser.add_argument("--self-test",action="store_true")
    args=parser.parse_args()
    self_test()
    if args.self_test:
        return
    if not args.ovvu or not args.fx or not args.output or args.rounds<1:
        parser.error("--ovvu, --fx, --output and positive --rounds required")
    paths={"ovvu":args.ovvu.resolve(),"fx":args.fx.resolve()}
    meta={k:dict(path=str(p),size=p.stat().st_size,sha256=hashlib.sha256(p.read_bytes()).hexdigest()) for k,p in paths.items()}
    args.output=args.output.resolve()
    output_dir=args.output.parent/(args.output.stem+"-diagnostics")
    output_dir.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="peer-version-") as td:
        d=pathlib.Path(td)
        v=subprocess.run([str(paths["fx"]),"--version"],cwd=d,env=environment(d,d),
            capture_output=True,text=True,check=True,timeout=10)
        meta["fx"]["version"]=v.stdout.strip()
    rows=[]
    with socket.socket(socket.AF_INET,socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1",0))
        listener.listen(4)
        endpoint=f"http://127.0.0.1:{listener.getsockname()[1]}"
        names=list(paths)
        for i in range(args.rounds+2):
            for name in names[i%2:]+names[:i%2]:
                rows.append(run_one(name,paths[name],i,output_dir,listener,endpoint))
                args.output.write_text(json.dumps(dict(status="partial",binaries=meta,rows=rows),indent=2))
            if i%10==0 or args.rounds<10:
                print("round",i,flush=True)
        tripwire(listener)
    assert all(hashlib.sha256(p.read_bytes()).hexdigest()==meta[k]["sha256"] for k,p in paths.items())
    result=dict(status="complete",mode="native-pty-posix-spawn-setsid-single-key-after-frame-v3",warmup_rounds=2,
                binaries=meta,rows=rows,summary=summarize(rows,names))
    args.output.write_text(json.dumps(result,indent=2))
    print(json.dumps(result["summary"],indent=2))

if __name__=="__main__":
    main()
