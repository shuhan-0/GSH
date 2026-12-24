"""Exercise the installed commands against the isolated, never-shown AppKit view only."""
import json, os, sys, subprocess, time, runpy
from pathlib import Path
from unittest.mock import patch
here=Path(__file__).resolve().parent
bridge=Path(sys.argv[2]).resolve() if len(sys.argv)>2 else here/"skills/gsh/scripts"
g,h=bridge/"gsh",bridge/"hand"
env=dict(os.environ)
env.pop('GSH_CLIENT',None)
env.pop('GSH_SESSION',None)
module=runpy.run_path(str(h))

# Capture exactly what would have been sent for foreground actions without posting events.
def parse(*args):
    with patch.object(sys,"argv",[str(h),*args,"--session","A","--client","B"]),patch.dict(
        module["eye"],endpoint=lambda:"fixture",request=lambda *a:dict(mode="window",session="A",features=["hand.v1"])),patch.dict(
        module["main"].__globals__,call=lambda path,session,op,**opts:dict(op=op,**opts)):
        return module["main"]()
assert parse("request")["scope"]=="background"
assert parse("request","--scope","foreground")["scope"]=="foreground"
assert parse("move","0.2","0.8","--unit")["x"]==.2
assert parse("scroll","1","1","-245","--dx","15","--image","A")["delta"]==-245
assert parse("click","22","33","--image","B","--count","2")["count"]==2
assert parse("scroll",".5",".5","-3","--unit","--via","line")["via"]=="line"
assert parse("type","你好")["text"]=="你好"
assert parse("scroll-to","@ref",".4")["fraction"]==.4
assert parse("key","cmd+a")["key"]=="cmd+a"
assert parse("click",".35",".45","--unit","--via","ax","--window","38")["window"]==38
assert parse("scroll",".5",".5","-1","--unit","--via","ax")["via"]=="ax"
print("PASS hand CLI payloads, no live dispatch",flush=True)

app=subprocess.Popen([sys.argv[1],"--offscreen","--isolated"],text=True,stdout=subprocess.PIPE)
def invoke(tool,*args,error=False):
    out=subprocess.run([tool,*args],env=env,text=True,capture_output=True,timeout=10)
    assert bool(out.returncode)==error, (out.returncode,out.stdout,out.stderr)
    return json.loads(out.stderr if error else out.stdout)
try:
    line=app.stdout.readline().strip()
    assert line.startswith("SOCKET "),line
    path=Path(line[7:])
    assert path.name==f"shell-{app.pid}.sock"
    env["GSH_SOCKET"]=str(path)
    status=invoke(g,"status")
    assert status["exercise"] and status["mode"]=="lab" and status["readOnly"]
    assert invoke(h,"controls",error=True)["error"]=="session_required"
    env["GSH_SESSION"]=status["session"]
    assert invoke(h,"press","Start","--session","old",error=True)["error"]=="session_changed"
    first=invoke(g,"image","--max-edge","420")
    nodes=invoke(g,"see")["items"]
    assert any(node.get("ref") for node in nodes)
    assert invoke(h,"controls")["items"]
    field=next(n["ref"] for n in nodes if n["name"]=="Filename")
    saved=invoke(h,"set",field,"Orchid","--look","120","--id","field")
    assert saved["timing"]["actionSeq"]>=1 and saved["timing"]["dispatchMs"]>=0
    assert Path(saved["view"]["path"]).is_file()
    assert invoke(h,"receipt","field")["result"]=="dispatched"
    assert invoke(h,"controls")["items"][0]["value"]=="Orchid"
    click = ("click","209","201","--image",first["imageID"])
    assert invoke(h,*click,"--strict",error=True)["error"]=="expired_image"
    response=invoke(h,*click)
    assert response["result"]=="dispatched" and response["stale"] is True, response
    assert invoke(h,"press","Reset","--look","120")["result"]=="dispatched"
    assert invoke(h,"set",field,"x","--id","field",error=True)["error"]=="refused"
    sub=invoke(g,"subscribe","--rect",".02",".17",".5",".22")["subscription"]
    assert invoke(h,"press","Start","--look","100")["result"]=="dispatched"
    time.sleep(.95)
    snap=invoke(g,"image","--subscription",sub,"--wait","1")
    current=invoke(g,"image")
    assert snap["retained"] and snap["version"]!=current["version"]
    assert any(row["name"]=="DONE" for row in invoke(h,"controls")["items"])
    assert invoke(g,"unsubscribe",sub)["released"]
    print("PASS isolated real socket, pinned session, controls, set, receipt, stale image dispatch and strict refusal, duplicate refusal, press, look, retained view")
finally:
    if app.poll() is None and "GSH_SESSION" in env and "path" in globals():
        sys.path.insert(0,str(here.parent/"GSH/SDK"))
        from gsh import Shell
        try:
            client=Shell(str(path))
            if client.session==env["GSH_SESSION"] and client.call("status").get("exercise"):
                client.call("finish-exercise")
                app.wait(timeout=4)
        except Exception:pass
    if app.poll() is None:
        app.terminate()
        app.wait(timeout=5)
    if 'path' in globals() and path.name==f"shell-{app.pid}.sock" and path.is_socket():path.unlink()
