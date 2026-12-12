"""Local resource probes, NOT the Linux Harness Lab protocol.
Only controlled offline echo fixtures. No credentials or live inference.
Runs on macOS/Linux; uses process-tree RSS, not PSS/cgroup accounting.
"""
import argparse, collections, hashlib, json, os, pathlib, signal, statistics, struct, subprocess, tempfile, time, zlib

def journal(path):
    if not path.exists(): return None
    data = path.read_bytes()
    if len(data)<8: return None
    assert data[:8] == b"LOGVYR\x01\0"
    off=8; counts=collections.Counter()
    while off+28<=len(data):
        n,k,res,seq,ts,crc=struct.unpack_from("<IHHQQI",data,off)
        assert not res and n<=1048576 and seq==sum(counts.values())
        assert zlib.crc32(data[off:off+24])==crc
        end=off+32+n
        if end>len(data): break
        assert zlib.crc32(data[off:end-4])==struct.unpack_from("<I",data,end-4)[0]
        counts[k]+=1; off=end
    return counts, data[:off]

def tree_rss(pid):
    result=subprocess.run(["/bin/ps","-axo","pid=,ppid=,rss="],capture_output=True,text=True,check=True)
    records=[tuple(map(int,l.split())) for l in result.stdout.splitlines() if len(l.split())==3]
    ids={pid}
    while True:
        new=ids|{p for p,parent,_ in records if parent in ids}
        if new==ids:break
        ids=new
    if not any(p==pid for p,_,_ in records): raise RuntimeError("root process absent")
    return sum(rss for p,_,rss in records if p in ids)*1024, len(ids)

def run(exe,case,turns,calls,script,root):
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        d=pathlib.Path(tmp); j=d/"journal.bin"; wire=d/"ansi"; err=d/"stderr"
        paths=[j]
        if case in ("16_sessions","16_sessions_memory"):
            paths += [d/f"session-{i:02}.bin" for i in range(1,16)]
            # Send one turn at a time; don't type through a pending modal.
            script=b""
        def snapshot():
            records=[journal(p) for p in paths]
            if any(r is None for r in records):return None
            counts=collections.Counter(); data=bytearray(); total=0
            for p,(c,raw) in zip(paths,records):
                counts.update(c);total+=len(raw)
                data.extend(struct.pack("<Q",len(raw)));data.extend(raw)
            if case in ("16_sessions","16_sessions_memory") and any(c[7]!=1 or c[14]!=1 for c,_ in records):return None
            return counts,bytes(data),total
        r,w=os.pipe()
        env={"HOME":str(d),"XDG_CONFIG_HOME":str(d/"config"),"XDG_DATA_HOME":str(d/"data"),"XDG_CACHE_HOME":str(d/"cache"),"PATH":"/usr/bin:/bin","LANG":"en_US.UTF-8","TERM":"xterm-256color","TMPDIR":str(d)}
        pid=None; reaped=False
        try:
            with wire.open("wb") as out,err.open("wb") as errors:
                actions=[(os.POSIX_SPAWN_DUP2,r,0),(os.POSIX_SPAWN_DUP2,out.fileno(),1),(os.POSIX_SPAWN_DUP2,errors.fileno(),2),(os.POSIX_SPAWN_CLOSE,w)]
                start=time.perf_counter_ns()
                pid=os.posix_spawn(str(exe),[str(exe),"tui-keys" if case=="16_sessions_memory" else "tui-keys-fixture",str(j),"120","40"],env,file_actions=actions)
                os.close(r);r=-1
                deadline=time.monotonic()+60
                def check():
                    if time.monotonic()>deadline:
                        raise TimeoutError((case,[(p.name, None if (r:=journal(p)) is None else dict(r[0])) for p in paths],err.read_text(errors="replace")[-500:]))
                    got,status,ru=os.wait4(pid,os.WNOHANG)
                    if got:
                        nonlocal reaped
                        reaped=True
                        raise RuntimeError(f"premature exit {os.waitstatus_to_exitcode(status)} {err.read_text(errors='replace')}")
                while not wire.stat().st_size:
                    check();time.sleep(.002)
                first=time.perf_counter_ns()
                if case in ("16_sessions","16_sessions_memory"):
                    for i,p in enumerate(paths):
                        if i:
                            os.write(w,b"\x0e"+os.fsencode(p)+b"\r")
                            while not p.exists():check();time.sleep(.005)
                        os.write(w,b"check\ry")
                        while True:
                            check();record=journal(p)
                            if record and record[0][7]==1 and record[0][14]==1:break
                            time.sleep(.005)
                elif script:os.write(w,script)
                while True:
                    check()
                    record=snapshot()
                    if record and record[0][7]==turns and record[0][14]==calls:break
                    time.sleep(.005)
                # Process remains open; let the last frame and fixture settle.
                time.sleep(.15)
                counts,data,total=snapshot()
                assert counts[7]==turns and counts[11]==counts[12]==counts[14]==calls
                assert not any(counts[k] for k in (6,8,9,10,13))
                end=time.perf_counter_ns()
                try:rss,procs=tree_rss(pid)
                except (OSError,subprocess.SubprocessError,RuntimeError) as e:
                    rss=procs=None
                    print("RSS unavailable:",str(e),flush=True)
                quit_at=time.perf_counter_ns();os.write(w,b"\x11");os.close(w);w=-1
                while True:
                    got,status,ru=os.wait4(pid,os.WNOHANG)
                    if got:reaped=True;break
                    if time.monotonic()>deadline:raise TimeoutError("quit")
                    time.sleep(.001)
                done=time.perf_counter_ns()
                assert os.waitstatus_to_exitcode(status)==0,err.read_text(errors="replace")
                final_counts,final_data,final_total=snapshot()
                assert counts==final_counts and data==final_data and total==final_total
                return dict(first_output_ms=(first-start)/1e6,wall_ms=(end-start)/1e6,cpu_ms=1000*(ru.ru_utime+ru.ru_stime),peak_root_rss_bytes=ru.ru_maxrss*(1 if os.uname().sysname=="Darwin" else 1024),settled_tree_rss_bytes=rss,settled_processes=procs,quit_ms=(done-quit_at)/1e6,ansi_bytes=wire.stat().st_size,journal_bytes=total,sessions=len(paths),sha256=hashlib.sha256(data).hexdigest(),turns=turns,calls=calls)
        finally:
            if r>=0:os.close(r)
            if w>=0:os.close(w)
            if pid is not None and not reaped:
                try:os.kill(pid,signal.SIGKILL)
                except ProcessLookupError:pass
                os.waitpid(pid,0)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binaries",nargs="+",type=pathlib.Path)
    parser.add_argument("--rounds",type=int,default=3)
    parser.add_argument("--only", choices=["startup_pipe","24_calls_8_turns","64_turns","16_sessions","16_sessions_memory"],action="append")
    parser.add_argument("--output",type=pathlib.Path,required=True)
    args=parser.parse_args()
    binaries=[p.resolve() for p in args.binaries]
    meta={str(p):dict(bytes=p.stat().st_size,sha256=hashlib.sha256(p.read_bytes()).hexdigest()) for p in binaries}
    print(json.dumps(meta),flush=True)
    cases=[("startup_pipe",0,0,b""),("24_calls_8_turns",8,24,b"inspect runtime\x10multi-step\ryyy"*8),("64_turns",64,64,b"check\ry"*64),("16_sessions",16,16,b""),("16_sessions_memory",16,16,b"")]
    if args.only: cases=[c for c in cases if c[0] in args.only]
    rows=[]
    for case,turns,calls,script in cases:
        for i in range(args.rounds+1):
            order=binaries[i%len(binaries):]+binaries[:i%len(binaries)]
            for p in order:
                row=run(p,case,turns,calls,script,args.output.resolve().parent)
                row.update(case=case,round=i,binary=str(p));rows.append(row)
                print(json.dumps(row),flush=True)
        assert len({r["sha256"] for r in rows if r["case"]==case})==1
    summary={}
    for case,*_ in cases:
        for p in binaries:
            group=[r for r in rows if r["case"]==case and r["binary"]==str(p) and r["round"]>0]
            summary[case+" "+str(p)]={k:statistics.median(r[k] for r in group) for k,v in group[0].items() if isinstance(v,(int,float)) and k!="round" and all(r[k] is not None for r in group)}
    assert all(hashlib.sha256(p.read_bytes()).hexdigest()==meta[str(p)]["sha256"] for p in binaries)
    args.output.write_text(json.dumps(dict(host=os.uname()._asdict() if hasattr(os.uname(),"_asdict") else list(os.uname()),binaries=meta,rows=rows,summary=summary),indent=2))
    print("SUMMARY",json.dumps(summary),flush=True)
if __name__=="__main__":main()
