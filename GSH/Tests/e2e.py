from pathlib import Path
import sys, time, os, subprocess, json
root=Path(__file__).resolve().parent.parent
sys.path.insert(0,str(root/"SDK"))
from gsh import Shell, ShellError

exe=Path(sys.argv[1]).resolve()
p=subprocess.Popen([str(exe),"--lab","--isolated"],stdout=subprocess.PIPE,text=True)
try:
    line=p.stdout.readline().strip()
    assert line.startswith("SOCKET "),line
    os.environ["GSH_SOCKET"]=line.split(" ",1)[1]
    def cli(*args):
        return json.loads(subprocess.check_output([str(root/"gsh"),*args],text=True))
    session=Shell()
    status=cli("status")
    print(status,flush=True)
    assert status["mode"]=="lab"
    assert cli("ax")["items"]
    assert status["api"] == "0.7"
    view=cli("see","--name","Start","--role","button")
    assert view["complete"] and len(view["items"]) == 1
    ref=view["items"][0]["ref"]
    def refuse(**kwargs):
        try:
            session.call("press",**kwargs)
        except ShellError:
            return
        raise AssertionError(kwargs)
    refuse(ref="@missing")
    refuse(ref=ref,role="text")
    refuse(name="Start",revision=-1)
    refuse(name="Start",expect="READY",action_id="old")
    assert cli("receipt","old")["result"] == "refused"
    assert cli("status")["status"] == "READY"
    field=cli("see","--name","Filename")["items"][0]["ref"]
    assert cli("set",field,"trial-73")["result"] == "dispatched"
    assert cli("see","--name","Filename")["items"][0]["value"] == "trial-73"
    assert cli("press",ref,"--id","send-73","--expect","DONE")["result"] == "verified"
    assert cli("receipt","send-73")["result"] == "verified"
    assert cli("press","Reset")["result"] == "dispatched"
    refuse(ref=ref,action_id="send-73")
    assert cli("status")["status"] == "READY"
    r=session.call("press",name="Start",action_id="missing",expect="ABSENT",timeout=.1)
    assert r["result"] == "unknown"
    assert session.call("receipt",action_id="missing")["result"] == "unknown"
    refuse(name="Start",action_id="missing")
    session.call("press",name="Reset")
    print("PASS see / role / refs / stale / verified / unknown / duplicate", flush=True)
    time.sleep(.3)
    quick=cli("ocr","--fast")
    assert quick["mode"]=="fast" and quick["items"]
    for _ in range(10):
        warm=session.call("ocr",fast=True)
        if warm.get("cached"): break
        time.sleep(.08)
    assert warm["cached"]
    session.call("press",name="Interrupt")
    time.sleep(.3)
    changed=session.call("ocr",fast=True)
    assert not changed["cached"] and any("BLOCKED" in it["text"].upper() for it in changed["items"])
    session.call("press",name="Reset")
    time.sleep(.3)
    print("PASS OCR cache + invalidation",flush=True)
    text=cli("ocr")["items"]
    print("OCR",text[:3],flush=True)
    assert any("READY" in item["text"].upper() for item in text)
    try:
        session.audio()
    except ShellError:
        pass
    else:
        raise AssertionError("audio must default to off")
    assert session.snapshot([0,0,.5,.5]).startswith(b"\x89PNG")
    assert cli("run",str(root/"Examples/export.json"))["state"]=="done"
    assert cli("status")["status"]=="DONE"
    assert cli("wait","--stable","100")["state"]=="done"
    session.call("press",name="Reset")
    job=session.run([{"op":"wait","state":"DONE"}],background=True)
    session.call("cancel",id=job)
    assert session.call("jobs")["jobs"][-1]["state"]=="cancelled"
    for steps in [
        [{"op":"wait","state":"DONE","timeout":.12}],
        [{"op":"press","name":"Start","require":{"state":"DONE"}}],
        [{"op":"press","name":"Interrupt"},{"op":"press","name":"Reset"}]
    ]:
        try:
            session.run(steps)
        except ShellError as exc:
            print("PASS expected failure",exc,flush=True)
        else:
            raise AssertionError(steps)
    assert session.call("status")["status"]=="BLOCKED"
    session.call("press",name="Reset")
    assert session.call("events",since=0)["events"]
    try:
        session.call("click",x=.5,y=.5)
    except ShellError:
        pass
    else:
        raise AssertionError("external action in lab")
    print("PASS CLI / SDK / OCR / PNG / workflow / timeout / interrupt / cancel",flush=True)
finally:
    if p.poll() is None: p.terminate()
    p.wait(timeout=5)
    if "GSH_SOCKET" in os.environ:
        local=Path(os.environ["GSH_SOCKET"])
        if local.name==f"shell-{p.pid}.sock" and local.is_socket():
            local.unlink()
