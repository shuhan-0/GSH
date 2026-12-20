"""Exercise the DSH CLI parser without sockets or desktop input."""
from pathlib import Path
import sys,runpy
script=Path(__file__).resolve().parents[2]/'DSH/skills/gsh/scripts/hand'
main=runpy.run_path(str(script))['main']
state=main.__globals__
state['eye']['endpoint']=lambda:'fake'
state['eye']['request']=lambda *args:dict(session='s',mode='window',features=['hand.v1','motion.v1'])
state['call']=lambda path,session,op,**q:dict(op=op,**q)
def cmd(*args):
    sys.argv=['hand',*args,'--session','s','--client','c']
    r=main()
    assert (r['action_id'],r['client'],r['op'])==('drag','c',args[0])
    return r
assert cmd('flow','[{"op":"click","x":0.1,"y":0.5}]','--id','drag')['steps'][0]['x']==0.1
assert cmd('flow-patch','drag','--version','0','--from','2','[{"op":"up"}]')['from']==2
assert cmd('flow-aim','drag','.2','.4','--step','1','--version','1')['step']==1
cmd('flow-stop','drag')
cmd('flow-status','drag')
print('PASS flow CLI format, no sockets')
try:
    cmd('click','.2','.4','--unit','--pointer-route','skylight','--id','drag')
    raise AssertionError('older host ignored experimental route')
except state['Failure'] as error:
    assert error.code=='update_required'
state['eye']['request']=lambda *args:dict(session='s',mode='window',features=['hand.v1','motion.v1','pointer-route.v1'])
for route in ('pid','local-pid','skylight'):
    for op,args in [('move',[]),('click',[]),('scroll',['-60'])]:
        assert cmd(op,'.2','.4',*args,'--unit','--pointer-route',route,'--id','drag')['pointerRoute']==route
    assert cmd('flow','[]','--pointer-route',route,'--id','drag')['pointerRoute']==route
print('PASS pointer routes and older host detection')
