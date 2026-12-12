"""Offline GEN97 credential lifetime A/B. No live profiles or network.
Reuse the existing macOS process resource sampler; numeric results only."""
import argparse, hashlib, json, os, pathlib, select, statistics, subprocess, time, tempfile
from native_idle_macos import sample

parser=argparse.ArgumentParser()
parser.add_argument("binary",type=pathlib.Path)
parser.add_argument("--out",type=pathlib.Path,default=pathlib.Path("target/gen98-profile-ab.json"))
parser.add_argument("--baseline",choices=["old","gen97","previous"],default="gen97")
a=parser.parse_args()
binary=a.binary.resolve()
rows=[]
fixture_root=tempfile.TemporaryDirectory(prefix="ovvu-profile-ab-")
for size in (2048,65536):
 fixture=pathlib.Path(fixture_root.name)/str(size)
 fixture.mkdir(mode=0o700)
 host="urn:uuid:00000000-0000-4000-8000-000000000001"
 profile=dict(client_id="oaiapp_fixture",subject="synthetic-account",host=host,expires_at=int(time.time())+3600,tokens=dict(id_token="i"*size,access_token="a"*2048,refresh_token="r"*size,token_type="Bearer",scope="openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",expires_in=3600))
 for name,data in (("host",host),("connection.json",json.dumps(profile,separators=(",",":")))):
  path=fixture/name
  fd=os.open(path,os.O_WRONLY|os.O_CREAT|os.O_EXCL,0o600)
  with os.fdopen(fd,"w") as stream:stream.write(data)
 for r in range(6):
  for mode in ((a.baseline,"new") if r%2==0 else ("new",a.baseline)):
   env={**os.environ,"OVVU_PROFILE_MODE":mode,"OVVU_PROFILE_BYTES":str(size),"OVVU_PROFILE_FIXTURE":str(fixture)}
   with subprocess.Popen([str(binary),"chatgpt_plan::live::tests::profile_retention_ab","--exact","--ignored","--nocapture","--test-threads=1"],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as p:
    try:
     data=bytearray(); end=time.monotonic()+15
     while b"profile_probe mode=" not in data or not data.endswith(b"\n"):
      assert select.select([p.stdout],[],[],max(0,end-time.monotonic()))[0],"probe timeout"
      chunk=os.read(p.stdout.fileno(),4096)
      assert chunk,"unexpected EOF"
      data.extend(chunk)
      assert len(data)<65536
     line=next(l for l in data.decode().splitlines() if "profile_probe mode=" in l)
     d=dict(x.split("=",1) for x in line.rsplit("profile_probe ",1)[1].split())
     assert d["mode"]==mode
     time.sleep(.025)
     m=sample(p.pid)
     p.stdin.write(b"done\n");p.stdin.flush()
     out,err=p.communicate(timeout=5)
     assert p.returncode==0,(out,err)
     rows.append(dict(round=r,case=size,mode=mode,struct_bytes=int(d["size"]),retained_string_bytes=int(d["retained_strings"]),prepare_ns=int(d["ns"]),rss_bytes=m.resident,footprint_bytes=m.footprint,process_cpu_ns=m.user_ns+m.system_ns,interrupt_wkups=m.interrupt_wkups,pkg_idle_wkups=m.pkg_idle_wkups,**{k:int(d[k]) for k in ("allocs","requested_bytes","live_bytes") if k in d}))
    finally:
     if p.poll() is None:p.kill();p.wait(timeout=5)
fixture_root.cleanup()
summary={}
for size in (2048,65536):
 result={}
 for mode in (a.baseline,"new"):
  group=[x for x in rows if x["case"]==size and x["mode"]==mode and x["round"]>0]
  assert len(group)==5
  result[mode]={k:statistics.median(x[k] for x in group) for k in group[0] if k not in ("round","case","mode")}
 assert result["new"]["struct_bytes"]<=result[a.baseline]["struct_bytes"]
 assert result["new"]["retained_string_bytes"]<=result[a.baseline]["retained_string_bytes"]
 summary[str(size)]=result
 print(size,json.dumps(result),flush=True)
a.out.write_text(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),rows=rows,summary=summary),indent=2))
# Numeric sender input only. Host and trapper items must be configured by the operator.
a.out.with_suffix(".sender.txt").write_text("".join(f"- ovvu.bench[{a.baseline},profile,{case},{mode},{metric}] {value}\n" for case,modes in summary.items() for mode,metrics in modes.items() for metric,value in metrics.items()))
