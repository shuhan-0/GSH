"""macOS: python3 -B test_bridge.py /path/to/GSHInspector [installed-bridge]"""
import json
import os
import secrets
import subprocess
import sys
import time
from pathlib import Path

root = Path(__file__).resolve().parent
bridge = Path(sys.argv[2]).resolve() if len(sys.argv)>2 else root/"skills/gsh/scripts/gsh"
sys.path.insert(0,str(root.parent/"GSH/SDK"))
from gsh import Shell

studio = subprocess.Popen([sys.argv[1],"--lab","--isolated"],text=True,stdout=subprocess.PIPE)
path = None
try:
    first = studio.stdout.readline().strip()
    assert first.startswith("SOCKET "), first
    path = Path(first.split(" ",1)[1])
    assert path.name == "shell-%s.sock"%studio.pid
    env = dict(os.environ,GSH_SOCKET=str(path))
    sdk=Shell(path=str(path))
    def run(*args):
        return json.loads(subprocess.check_output([bridge,*args],env=env,text=True,timeout=100))
    def reject(*args):
        p=subprocess.run([bridge,*args],env=env,text=True,capture_output=True,timeout=6)
        assert p.returncode and not p.stdout, (args,p.stdout)
        return p.stderr
    def watch(*args):
        p=subprocess.Popen([bridge,"watch","--session",session,"--seconds","5",*args],
                           env=env,text=True,stdout=subprocess.PIPE)
        time.sleep(.55)
        return p
    def collect(p):
        text=p.communicate(timeout=8)[0]
        print(text.strip(),flush=True)
        return json.loads(text)
    status=run("status")
    session=status["session"]
    assert status["mode"]=="lab" and status["readOnly"]
    initial=run("see")
    assert len(initial["items"])==5 and initial["source"]=="lab"
    assert any("ref" in i for i in initial["items"])
    time.sleep(.6)
    full=run("see","--with-ocr","--fast")
    print(json.dumps(full,ensure_ascii=False),flush=True)
    assert full["consistency"]=="bracketed" and [{k:v for k,v in i.items() if k!="ref"} for i in full["items"]]==[{k:v for k,v in i.items() if k!="ref"} for i in initial["items"]]
    assert "READY" not in full["extraText"]
    assert "READY" in run("ocr","--fast")["items"]
    assert "confidence" in run("ocr","--fast","--detail")["items"][0]
    assert run("watch","--seconds","1")["change"]=="timeout"
    w=watch()
    value="TEST-"+secrets.token_hex(3).upper()
    sdk.call("set",name="Filename",text=value)
    result=collect(w)
    assert result["change"]=="semantic" and result["diff"][0]["after"]==value
    w=watch()
    sdk.call("press",name="Start")
    result=collect(w)
    assert any(d.get("after")=="RUNNING" for d in result["diff"])
    assert any(d.get("after") is False for d in result["diff"])
    time.sleep(1)
    sdk.call("press",name="Reset")
    w=watch()
    sdk.call("press",name="Start")
    sdk.call("press",name="Reset")
    result=collect(w)
    assert ["READY","RUNNING"] in result["transitions"]
    time.sleep(.4)
    w=watch("--text","--fast")
    sdk.call("press",name="Interrupt")
    result=collect(w)
    assert any("BLOCKED" in d.get("added","") for d in result["diff"])
    w=watch("--pixels")
    sdk.call("press",name="Reset")
    pixels=collect(w)
    assert pixels["change"]=="pixels" and len(pixels["pixels"])==4
    assert json.loads(reject("see","--session","old"))["error"]=="session_changed"
    for op in "request run cancel press set click scroll key type move focus snapshot audio".split():
        reject(op)
    print("PASS 0.7.1 DSH controls, OCR, combined view, diffs, transitions, session and read-only limits")
finally:
    if studio.poll() is None: studio.terminate()
    studio.wait(timeout=6)
    if path and path.name=="shell-%s.sock"%studio.pid and path.is_socket():
        path.unlink()
