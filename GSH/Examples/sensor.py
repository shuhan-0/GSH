"""Run with python3 -B Examples/sensor.py after enabling CLI on the practice window."""
import sys
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[1]/"SDK"))
from gsh import Shell

shell=Shell()
if shell.call("status")["mode"]!="lab":
    raise SystemExit("请选择练习窗口")
job=shell.run([
    {"op":"press","name":"Reset"},
    {"op":"press","name":"Start","require":{"state":"READY"}},
    {"op":"wait","state":"DONE","timeout":5},
    {"op":"wait","stable":200,"rect":[0.05,0.2,0.7,0.35]}
])
print(job)
print(shell.call("ocr",rect=[0.02,0.15,0.88,0.5],fast=True)["items"])
