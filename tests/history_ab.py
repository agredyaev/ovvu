"""Matched fresh-process GEN96 journal encoding A/B, no live provider."""
import argparse,hashlib,json,statistics,subprocess,tempfile,pathlib
parser=argparse.ArgumentParser()
parser.add_argument("binary",type=pathlib.Path)
parser.add_argument("--out",type=pathlib.Path,default=pathlib.Path("target/gen96-history-final.json"))
parser.add_argument("--modes",nargs="+",default=["old","adaptive"],choices=["old","adaptive"])
a=parser.parse_args()
assert "old" in a.modes and len(set(a.modes))==len(a.modes)
binary=a.binary.resolve()
cases=["empty","64k","900k","mixed","history511","discard","escaped"]
rows=[]
with tempfile.TemporaryDirectory(prefix="gen96-",dir=a.out.resolve().parent) as tmp:
 tmp=pathlib.Path(tmp)
 for case in cases:
  path=tmp/(case+".bin")
  wire=tmp/"wire.json"
  def run(mode):
   env={"OVVU_HISTORY_PATH":str(path),"OVVU_HISTORY_MODE":mode,"OVVU_HISTORY_CASE":case,"OVVU_HISTORY_WIRE":str(wire)}
   r=subprocess.run([str(binary),"history_ab","--exact","--ignored","--nocapture","--test-threads=1"],env=env,capture_output=True,text=True,timeout=60)
   assert r.returncode==0,(r.stdout,r.stderr)
   if mode=="setup":return
   line=next(l for l in r.stdout.splitlines() if "history_ab mode=" in l)
   d=dict(x.split("=",1) for x in line.rsplit("history_ab ",1)[1].split())
   body=wire.read_bytes();obj=json.loads(body)
   assert obj["model"]=="fixture-model" and obj["store"] is False and obj["stream"] is True
   assert obj["input"][-1]=={"role":"user","content":"next"}
   if case in ("empty","discard"):assert len(obj["input"])==1
   elif case=="history511":assert len(obj["input"])==511
   else:assert len(obj["input"])==3
   if case in ("64k","900k"):assert obj["input"][1]["content"]=="a"*(65536 if case=="64k" else 900000)
   if case=="escaped":assert obj["input"][1]["content"]=="\0"*100000
   if case=="history511":assert obj["input"][:-1]==[{"role":role,"content":c*1024} for _ in range(255) for role,c in (("user","u"),("assistant","a"))]
   d={k:int(v) if k!="mode" else v for k,v in d.items()}
   d.update(sha256=hashlib.sha256(body).hexdigest())
   return d,body
  run("setup")
  for rnd in range(6):
   pair={}
   order=a.modes[rnd%len(a.modes):]+a.modes[:rnd%len(a.modes)]
   for mode in order:
    d,b=run(mode);d.update(case=case,round=rnd);rows.append(d);pair[mode]=b
   assert all(b==pair["old"] for b in pair.values()),(case,rnd)
  print("PASS",case,flush=True)
summary={}
for case in cases:
 summary[case]={}
 for mode in a.modes:
  group=[x for x in rows if x["case"]==case and x["mode"]==mode and x["round"]>0]
  summary[case][mode]={k:statistics.median(r[k] for r in group) for k in ("ns","peak_heap","allocs","rss_before","rss_after","footprint_before","footprint_after","wire_bytes")}
 print(case,json.dumps(summary[case]),flush=True)
a.out.write_text(json.dumps(dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),rows=rows,summary=summary),indent=2))
