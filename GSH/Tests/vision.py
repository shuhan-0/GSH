"""Isolated Studio RPC integration. Uses no live desktop or external application."""
import json, os, struct, time, subprocess, sys
from pathlib import Path
root=Path(__file__).resolve().parents[1]
sys.path.insert(0,str(root/"SDK"))
from gsh import Shell, ShellError

def reject(fn, reason):
    try: fn()
    except ShellError as err:
        assert reason in str(err),(reason,err)
    else: raise AssertionError(reason)

def main():
    process=subprocess.Popen([sys.argv[1],"--lab","--isolated"],stdout=subprocess.PIPE,text=True)
    path=None
    bridge=Path(sys.argv[2]) if len(sys.argv)>2 else root.parent/"DSH/skills/gsh/scripts/gsh"
    try:
        line=process.stdout.readline().strip()
        assert line.startswith("SOCKET "),line
        path=Path(line.split(" ",1)[1])
        assert path.name==f"shell-{process.pid}.sock"
        env=dict(os.environ,GSH_SOCKET=str(path))
        shell=Shell(str(path))
        assert shell.call("status")["mode"]=="lab"
        def dsh(*args):
            return json.loads(subprocess.check_output([bridge,*args,"--session",shell.session],env=env,text=True))
        time.sleep(.65)
        a=shell.image()
        assert a["imageSize"]==list(struct.unpack(">II",a["data"][16:24]))
        rect=[0,.15,.7,.28]
        t=dsh("subscribe","--rect",*map(str,rect))["subscription"]
        b=shell.subscribe(policy="events",hz=4)["subscription"]
        reject(lambda:shell.subscribe(minDelta=256),"invalid_delta")
        shell.call("press",name="Start")
        time.sleep(1.5)
        held=dsh("next",t)
        assert held["state"]=="ready",held
        assert shell.call("status")["status"]=="DONE"
        v=held["version"]
        pic=shell.image(subscription=t,version=v)
        assert pic["pixels"]==held["pixels"] and pic["retained"]
        assert shell.image(subscription=t,rect=[.1,.2,.1,.1],maxEdge=48)["imageSize"][0]==48
        local=dsh("image","--subscription",t,"--version",v,"--wait","1")
        file=Path(local["path"])
        assert file.read_bytes()==pic["data"] and file.stat().st_mode & 0o777==0o600
        assert file.parent.stat().st_mode & 0o777==0o700
        print("PASS pinned ROI after process delay, binary PNG, nested crop, DSH attachment",pic["imageSize"],flush=True)
        reject(lambda:shell.image(version=v),"expired")
        reject(lambda:shell.image(version=a["version"]),"expired")
        reject(lambda:shell.image(subscription=t,rect=[0,0,1,1]),"outside_retained")
        reject(lambda:shell.image(subscription=b),"metadata_only")
        assert dsh("unsubscribe",t)["released"]
        reject(lambda:shell.image(subscription=t),"expired")
        events=shell.next(b)
        assert events["cursor"]>0 and not events["gap"],events
        assert shell.next(b,events["cursor"])["events"]==[]
        shell.unsubscribe(b)
        r=[shell.subscribe(ttl=1)["subscription"] for _ in range(8)]
        reject(lambda:shell.subscribe(),"budget_exceeded")
        time.sleep(1.2)
        reject(lambda:shell.next(r[0]),"expired")
        print("PASS explicit expiration, bounds, independent cancellation, events, budget and TTL",flush=True)
        print("permissions",shell.call("status")["axTrusted"],flush=True)
        original=shell.session
        shell.session="obsolete"
        reject(lambda:shell.image(),"会话")
        shell.session=original
        process.terminate()
        process.wait(timeout=6)
        assert not file.exists(),"attachment left after normal shutdown"
    finally:
        if process.poll() is None: process.terminate()
        process.wait(timeout=6)
        if path and path.name==f"shell-{process.pid}.sock" and path.is_socket(): path.unlink()

if __name__=="__main__": main()
