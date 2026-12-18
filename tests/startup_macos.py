"""Matched startup benchmark. Pipe by default; --pty runs native macOS TUI.
Fresh journals, typed harmless key, full frame oracle. No model or tools.
"""
import argparse, hashlib, json, os, pathlib, pty, select, signal, statistics, struct, tempfile, termios, time
from native_idle_macos import Frame, WIDTH, HEIGHT

def sample(exe,native,reopen,production=False):
    with tempfile.TemporaryDirectory() as td:
        d=pathlib.Path(td)
        j=d/"j.bin"
        if reopen:
            with j.open("xb") as f:
                f.write(b"LOGVYR\x01\0");f.flush();os.fsync(f.fileno())
        env={"HOME":td,"PATH":"/usr/bin:/bin","TMPDIR":td,"TERM":"xterm-256color","LANG":"en_US.UTF-8"}
        pid=None;reaped=False
        if native:
            a,r=pty.openpty()
            fcntl=__import__("fcntl")
            fcntl.ioctl(r,termios.TIOCSWINSZ,struct.pack("HHHH",HEIGHT,WIDTH,0,0))
            w,b=a,r
            args=[str(exe),"tui" if production else "tui-fixture",str(j)]
        else:
            r,w=os.pipe();a,b=os.pipe()
            args=[str(exe),"tui-keys-fixture",str(j),str(WIDTH),str(HEIGHT)]
        if reopen: args.append("--open")
        fds={r,w,a,b}
        try:
            with open(d/"err","wb") as err:
                actions=[(os.POSIX_SPAWN_DUP2,r,0),(os.POSIX_SPAWN_DUP2,b,1),(os.POSIX_SPAWN_DUP2,err.fileno(),2)]
                actions.extend((os.POSIX_SPAWN_CLOSE,fd) for fd in fds)
                frame=Frame()
                # Controlled pipe: have the harmless key waiting before exec.
                # Native PTY: wait for raw mode and initial footer.
                if not native: os.write(w,b"z")
                t=time.perf_counter_ns()
                pid=os.posix_spawn(str(exe),args,env,file_actions=actions)
                for fd in {r,b}:os.close(fd);fds.remove(fd)
                first=None; footer=None; sent=not native; deadline=time.monotonic()+10
                wire=bytearray()
                # Exact current layout cursor + style + harmless key, not a
                # generic 'z' substring. Validate full decoded frame afterwards.
                marker=b"\x1b[37;7H\x1b[0;90mz"
                hints=(b"^P Help", b"Ctrl+P Help") if production else (b"Ctrl+P Commands",)
                while True:
                    remain=deadline-time.monotonic()
                    assert remain>0 and select.select([a],[],[],remain)[0],"startup timeout"
                    data=os.read(a,65536);now=time.perf_counter_ns()
                    assert data,(d/"err").read_text()
                    if first is None:first=now
                    wire.extend(data)
                    if footer is None and any(hint in wire for hint in hints):
                        footer=now
                        if not sent: os.write(w,b"z");sent=True
                    if sent and marker in wire:
                        ready=now;break
                assert footer is not None
                # Complete the typed-key frame if a read split the diff.
                while not wire.endswith(b"\x1b[0m"):
                    remain=deadline-time.monotonic()
                    assert remain>0 and select.select([a],[],[],remain)[0]
                    data=os.read(a,65536);assert data
                    wire.extend(data)
                frame.feed(wire)
                assert frame.line(36).strip()=="❯ z" and any(hint.decode() in frame.line(39) for hint in hints)
                os.write(w,b"\x11")
                while True:
                    got,status,ru=os.wait4(pid,os.WNOHANG)
                    if got:reaped=True;break
                    assert time.monotonic()<deadline,"quit timeout"
                    if select.select([a],[],[],.001)[0]:
                        try:os.read(a,65536)
                        except OSError:
                            if not native:raise
                assert os.waitstatus_to_exitcode(status)==0,(d/"err").read_text()
                assert j.read_bytes()==b"LOGVYR\x01\0"
                return dict(first_byte_ms=(first-t)/1e6,footer_ms=(footer-t)/1e6,key_echo_ms=(ready-t)/1e6,cpu_ms=1000*(ru.ru_utime+ru.ru_stime),peak_rss_bytes=ru.ru_maxrss,ansi_bytes=len(wire))
        finally:
            for fd in fds:os.close(fd)
            if pid is not None and not reaped:
                try:os.kill(pid,signal.SIGKILL)
                except ProcessLookupError:pass
                os.waitpid(pid,0)

# GEN83 measured this exact GEN80 Core executable at 4.721583 ms
# native PTY p50 (target/gen82-native-startup.json). Keep it fixed across
# generations; a recent candidate must never become the only baseline.
REFERENCE_SHA256="93bbc136552e56c17ad3cb1faeb8d6386105b169bd70996ea7286a07ff6e64b4"
STARTUP_LIMIT_MS=4.0
# The historical reference was 4.722 ms. A separate environment
# threshold must not relax the candidate budget.
REFERENCE_ENV_LIMIT_MS=5.0
# Provisional practical tolerance for matched medians, not a significance test.
RELATIVE_LIMIT=1.05

def startup_gate(summary, paths, compare_existing=False):
    baseline=summary[str(paths[0])]["key_echo_ms"]["p50"]
    results={}
    for path in paths[1:]:
        candidate=summary[str(path)]["key_echo_ms"]["p50"]
        results[str(path)]=dict(
            p50_ms=candidate,
            relative_to_reference=candidate/baseline,
            absolute_pass=candidate<STARTUP_LIMIT_MS,
            relative_pass=candidate<=baseline*RELATIVE_LIMIT,
            target_met=candidate<STARTUP_LIMIT_MS)
    matched={}
    if compare_existing:
        previous=results[str(paths[1])]["p50_ms"]
        for path in paths[2:]:
            ratio=results[str(path)]["p50_ms"]/previous
            matched[str(path)]=dict(relative_to_existing=ratio,pass_limit=ratio<=RELATIVE_LIMIT)
    required=paths[2:] if compare_existing else paths[1:]
    if baseline>REFERENCE_ENV_LIMIT_MS:
        verdict="BLOCKED_REFERENCE_SLOW"
    elif all(results[str(p)]["absolute_pass"] and results[str(p)]["relative_pass"] for p in required) and all(r["pass_limit"] for r in matched.values()):
        verdict="PASS"
    else:
        verdict="FAIL"
    return dict(verdict=verdict,reference_p50_ms=baseline,
                limit_ms=STARTUP_LIMIT_MS,target_ms=STARTUP_LIMIT_MS,
                reference_environment_limit_ms=REFERENCE_ENV_LIMIT_MS,
                relative_limit=RELATIVE_LIMIT,candidates=results,matched=matched)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries",nargs="+",type=pathlib.Path)
    parser.add_argument("--rounds",type=int,default=30)
    parser.add_argument("--pty",action="store_true")
    parser.add_argument("--reopen",action="store_true")
    parser.add_argument("--production",action="append",type=pathlib.Path,default=[],help="production tui (no fixture); must be among native PTY binaries")
    parser.add_argument("--output",type=pathlib.Path,required=True)
    parser.add_argument("--gate",action="store_true",help="fixed GEN83 reference; native PTY, fresh journal, at least 100 matched rounds")
    parser.add_argument("--compare-existing",action="store_true",help="with --gate compare candidates after the pre-change binary in position two")
    args=parser.parse_args()
    paths=[p.resolve() for p in args.binaries]
    production={p.resolve() for p in args.production}
    if production and (not args.pty or not production.issubset(paths)):
        parser.error("--production requires --pty and named binaries")
    if args.gate and (not args.pty or args.reopen or args.rounds<100 or len(set(paths))!=len(paths) or len(paths)<2):
        parser.error("--gate requires --pty, fresh journals, >=100 rounds and distinct reference/candidate binaries")
    if args.compare_existing and (not args.gate or len(paths)<3):
        parser.error("--compare-existing requires --gate and binaries ordered frozen reference, existing, candidate")
    meta={str(p):dict(bytes=p.stat().st_size,sha256=hashlib.sha256(p.read_bytes()).hexdigest()) for p in paths}
    if args.gate and meta[str(paths[0])]["sha256"]!=REFERENCE_SHA256:
        parser.error("first binary must be the frozen GEN83 reference (GEN80 Core SHA256)")
    if args.gate:
        # Distinguish an unavailable native environment from a slow candidate.
        try:
            master,slave=pty.openpty()
        except OSError as e:
            result=dict(mode="pty",binaries=meta,rows=[],
                        gate=dict(verdict="BLOCKED_PTY",reason=str(e)))
            args.output.write_text(json.dumps(result,indent=2))
            print(json.dumps(result["gate"],indent=2))
            raise SystemExit(2)
        else:
            os.close(master);os.close(slave)
    rows=[]
    for i in range(args.rounds+2):
        for p in paths[i%len(paths):]+paths[:i%len(paths)]:
            row=sample(p,args.pty,args.reopen,p in production)
            row.update(binary=str(p),round=i)
            rows.append(row)
        if i%10==0:print("round",i,flush=True)
    summary={}
    for p in paths:
        group=[r for r in rows if r["binary"]==str(p) and r["round"]>1]
        summary[str(p)]={k:dict(p50=statistics.median(r[k] for r in group),min=min(r[k] for r in group),max=max(r[k] for r in group)) for k in ["first_byte_ms","footer_ms","key_echo_ms","cpu_ms","peak_rss_bytes","ansi_bytes"]}
    assert all(hashlib.sha256(p.read_bytes()).hexdigest()==meta[str(p)]["sha256"] for p in paths)
    result=dict(mode="pty" if args.pty else "pipe",reopen=args.reopen,binaries=meta,rows=rows,summary=summary,production_binaries=sorted(map(str,production)))
    if args.gate:
        result["gate"]=startup_gate(summary,paths,args.compare_existing)
    args.output.write_text(json.dumps(result,indent=2))
    print(json.dumps(summary,indent=2))
    if args.gate:
        print(json.dumps(result["gate"],indent=2))
        if result["gate"]["verdict"]!="PASS":
            raise SystemExit(2)

if __name__=="__main__":main()
