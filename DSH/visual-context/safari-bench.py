"""Run only on an explicitly paired background window containing fixture.html.
The operator opens the local file in Safari. This script never opens or activates Safari.
"""
import argparse,json,os,re,subprocess,time
from pathlib import Path
hand=Path(__file__).resolve().parents[1]/"skills/gsh/scripts/hand"
def run(*args):
    p=subprocess.run([hand,*args],capture_output=True,text=True,timeout=20)
    return json.loads(p.stderr if p.returncode else p.stdout)
def probe():
    s=run("status")
    if not s.get("granted") or s.get("scope")!="background" or s.get("targetFront") is not False or s.get("autoTarget"):
        raise SystemExit("Select the fixture window in background mode first.")
    nodes=run("controls").get("items",[])
    for n in nodes:
        match=re.search(r"GSH-PROBE (\d+) × (\d+) · y=(\d+) · n=(\d+)",n.get("name",""))
        if match:return tuple(map(int,match.groups()))
    raise SystemExit("Fixture marker unavailable. No more input.")
def trial(backend,sign):
    before=probe()
    if backend=="key":cmd=["key","pagedown" if sign<0 else "pageup"]
    else:cmd=["scroll",".5",".5",str(sign*{"wheel":450,"line":5,"ax":1}[backend]),"--unit","--via",backend]
    t=time.monotonic()
    result=run(*cmd)
    posted=time.monotonic()
    first=None
    while True:
        after=probe()
        elapsed=time.monotonic()-posted
        if after[2]!=before[2] and first is None:first=elapsed
        if elapsed>=1.2 or result.get("error"):break
        time.sleep(.08)
    print(json.dumps(dict(backend=backend,before=before,after=after,dispatch=result,
        observedMove=(after[2]-before[2])*sign<0,cliMs=round((posted-t)*1000,1),
        firstObservedMs=None if first is None else round(first*1000,1))),flush=True)
if __name__=="__main__":
    parser=argparse.ArgumentParser()
    parser.add_argument("--rounds",type=int,default=1)
    args=parser.parse_args()
    if not os.environ.get("GSH_CLIENT") or not os.environ.get("GSH_SESSION"):raise SystemExit("GSH_SESSION and GSH_CLIENT required")
    for _ in range(args.rounds):
        for mode in ("wheel","line","ax","key"):
            w,h,y,n=probe()
            trial(mode,1 if y>2*h else -1)
