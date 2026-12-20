"""Deterministic transport and observation tests. Does not read a desktop."""
import io
from pathlib import Path
import runpy
from types import SimpleNamespace
from unittest.mock import patch

module=runpy.run_path(str(Path(__file__).parent/"skills/gsh/scripts/gsh"))
Reader=module["Reader"]
Failure=module["Failure"]
req=module["request"]
def fails(code,fn):
    try:
        fn()
    except Failure as e:
        assert e.code==code, (code,e.code)
    else:
        raise AssertionError(code)
def reply(text):
    with patch("socket.socket") as conn:
        conn.return_value.__enter__.return_value.makefile.return_value=io.BytesIO(text)
        req("fixture","status",None,{},1)

fails("response_too_large",lambda:reply(b'X'*(4*1024*1024+1)))
fails("interrupted",lambda:reply(b'{"ok":'))
fails("suspended",lambda:reply('{"error":"采集已暂停"}\n'.encode()))
fails("session_changed",lambda:reply('{"error":"请绑定当前会话"}\n'.encode()))
r=Reader.__new__(Reader)
r.args=SimpleNamespace(pixels=False,seconds=1,text=False,op="see",with_ocr=True,fast=True)
r.state={"seq":0}
r.path="fixture"
r.session="session-a"
r.deadline=None
calls=[]
def network(path,op,session,params,timeout):
    calls.append(session)
    if len(calls)==1:
        raise BrokenPipeError()
    return {"session":"session-b"}
with patch.dict(Reader.read.__globals__,request=network):
    fails("session_changed",lambda:r.read("status"))
    assert calls==["session-a","session-a"]
view={"source":"ax","complete":True,"content":7,"items":[{"name":"A","role":"button","enabled":True}]}
r.read=lambda *a,**kw:{"seq":1,"gap":False,"events":[{"kind":"change","pixels":[5,4,3,2]}]}
r.sample=lambda *a:view
assert r.watch()=={"change":"timeout","pixelsChanged":True}
r.sample=lambda *a:dict(view,complete=False)
assert r.watch()["reason"]=="partial_controls"
r.sample=lambda *a:dict(view,source="ocr",complete=False)
assert r.watch()["reason"]=="partial_ocr"
r.sample=lambda text=False,*a:dict(view,content=8) if text else view
fails("unstable",r.observe)
r.sample=lambda *a:view
r.read=lambda *a,**kw:{"seq":1,"gap":False,"events":[{"kind":"capture.resumed"}]}
assert r.watch()["reason"]=="capture_paused"
print("PASS short/oversized response, suspend, pinned retry, animation noise, incomplete AX, stale combined view, capture gap")
