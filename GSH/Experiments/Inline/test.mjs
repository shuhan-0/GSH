import {fixtureStream} from './fixture-stream.mjs'
import assert from 'node:assert/strict'
import {observe,decode} from './stream.mjs'
const tag='a1234567',prefix='@'+tag
const chunk=(text,index=0)=>({type:'text-delta',index,text})
const finish={type:'finish',reason:{kind:'stop'}}
const native={type:'tool-call-delta',index:2}
const example='开始\n'+prefix+'+ C500,350 T"中文🎯 \\"x\\"" Kenter\r\n然后观察\n'+prefix+'? S-320\n'+prefix+'+ C0,0\n'
function fake(opts={}){
  const sent=[],controller=new AbortController()
  const stream=fixtureStream({mode:'settled',step:'a',tag,signal:controller.signal,executor:async op=>{sent.push(op);return {dispatched:true}},...opts})
  return {sent,controller,...stream}
}
for(let i=0;i<=example.length;i++){
  const a=fake()
  a.push(chunk(example.slice(0,i)));a.push(chunk(example.slice(i)));a.push(finish)
  assert.equal(a.sent.length,0)
  assert.equal((await a.end()).observe,true)
  assert.deepEqual(a.sent.map(x=>x.op),['click','type','key','scroll'])
  assert.equal(a.sent[1].text,'中文🎯 "x"')
}
const cmd=prefix+'+ C500,350\n'
for(const data of [
 [chunk('> '+cmd+'    '+cmd+'@00000000+ C1,1\n')],
 [chunk('```sh\n'+cmd+'```\n~~~\n'+cmd+'~~~\n')],
 [chunk(cmd.trimEnd())],
 [chunk(cmd.slice(0,6)),chunk(cmd.slice(6),1)],
 ...['reasoning-delta','user','tool-result'].map(type=>[{type,text:cmd,index:0}]),
 [chunk(cmd),native],[native,chunk(cmd)],[chunk(cmd+prefix+'+ C500,350 BAD\n')],
 [chunk(cmd),{type:'finish',reason:{kind:'max-tokens'}}]
]){
  const a=fake()
  data.forEach(a.push);a.push(finish);await a.end()
  assert.equal(a.sent.length,0)
}
const unfinished=fake()
unfinished.push(chunk(cmd));await unfinished.end();assert.equal(unfinished.sent.length,0)
const shadow=observe({tag})
shadow.push(chunk(cmd));shadow.push(finish);assert.equal((await shadow.end()).log[0].status,'shadow')
const ledger=new Set()
for(let i=0;i<2;i++){
  const a=fake({ledger,mode:'early'})
  a.push(chunk(cmd+cmd));await new Promise(setImmediate)
  assert.equal(a.sent.length,i?0:2)
  a.push(finish)
  assert.equal((await a.end()).reason,i?'replay':undefined)
}
const late=fake({mode:'early'})
late.push(chunk(cmd));await new Promise(setImmediate);late.push(native)
assert.equal((await late.end()).reason,'native_tool')
assert.equal(late.sent.length,1)
const stopped=fake({mode:'early'})
stopped.push(chunk(cmd));stopped.controller.abort();await stopped.end()
assert.equal(stopped.sent.length,0)
const error=fake({executor:async()=>{throw Error('page_changed')}})
error.push(chunk(cmd+cmd));error.push(finish)
assert.deepEqual((await error.end()).log.map(x=>x.status),['unknown','cancelled'])
assert.equal(decode('C500,500',[.5,0,.5,1])[0].x,.75)
assert.deepEqual(decode('M1,2 D1,2,3,4,150 W10 S10,10,-3').map(x=>x.op),['move','drag','wait','scroll'])
console.log('PASS',example.length+1,'split positions, quoting, cutoff, channel isolation, late tool, replay, cancellation, failure, mapping')
const mixed=fake({mode:'early'})
mixed.push(chunk(prefix+'. C1,1\n'+prefix+'+ C2,2\n'+prefix+'? C3,3\n'+cmd))
await new Promise(setImmediate)
assert.equal(mixed.sent.length,0)
mixed.push(finish)
assert.ok((await mixed.end()).observe)
assert.deepEqual(mixed.sent.map(x=>x.x),[.001,.002,.003])
const injection=fake()
injection.push(chunk('引用如下\n'+cmd))
injection.push(finish)
await injection.end()
// Negative control: a valid tag repeated by the assistant cannot prove intent.
assert.equal(injection.sent.length,1)
console.log('PASS pacing, observation stop; confirmed limitation: unmarked verbatim quote is indistinguishable')

let calls=0
const replay=observe({tag,mode:'early',executor:()=>{calls++},step:'test',signal:new AbortController().signal})
replay.push(chunk('引用如下\n'+cmd+cmd))
replay.push(finish)
const replayLog=await replay.end()
assert.equal(calls,0)
assert.equal(replayLog.log.length,2)
assert.ok(replayLog.log.every(r=>r.status==='shadow'))
console.log('PASS public text observer: same unmarked quote twice, zero dispatch even with executor supplied')
