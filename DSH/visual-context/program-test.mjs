import {Program} from './program.mjs'
import assert from 'node:assert/strict'
const p=new Program(),signal=new AbortController().signal
const when={role:'button',name:'关闭提示'}
let items=[when],clicks=0
const io={elements:async()=>items,press:async()=>clicks++,hand:async()=>clicks++}
const cmd=a=>p.execute(a,io,signal)
const tick=()=>p.checkpoint(io,signal)
await cmd({op:'save',name:'close',when})
await tick();await tick();assert.equal(clicks,1)
items=[];await tick()
items=[when];await cmd({op:'pause',name:'close'});await tick();assert.equal(clicks,1)
await cmd({op:'resume',name:'close'});await tick();assert.equal(clicks,2)
items=[when,when];await tick();assert.equal(p.list()[0].last,'ambiguous_element')
await cmd({op:'delete',name:'close'})
assert.equal(p.context(),'')
items=[]
const result=await cmd({op:'run',steps:[{op:'if',...when,commands:'key enter'},{op:'wait',...when,ms:1},{op:'hand',commands:'click 1 1'}]})
assert.equal(result.error,'element_timeout');assert.equal(result.skipped,1);assert.equal(clicks,2)
const running=cmd({op:'run',steps:[{op:'wait',...when,ms:5000}]})
assert.deepEqual((await cmd({op:"list"})).presets,[])
p.clear()
assert.equal((await running).ok,false)
console.log('PASS edge trigger, pause/resume, ambiguity, delete, branch, timeout, cancellation')
const w=new Program()
items=[]
await w.execute({op:'save',name:'dismiss',when},io,signal)
setTimeout(()=>items=[when],20)
assert.equal((await w.execute({op:'watch',ms:1000},io,signal)).done,1)
assert.equal(clicks,3)
items=[]
await w.checkpoint(io,signal)
let seen=[]
const run=await w.execute({op:'run',steps:[{op:'hand',commands:'key a'},{op:'hand',commands:'key b'}]},{
 ...io,hand:async c=>{seen.push(c);items=[when]},press:async()=>seen.push('dismiss')
},signal)
assert.ok(run.ok)
assert.deepEqual(seen,['key a','dismiss','key b'])
console.log('PASS local watch and inter-step triggers')

const batch=new Program()
const field={role:'AXTextField',name:'Query'},box={role:'AXCheckBox',name:'Include'}
const set={op:'set',...field,text:'value'},check={op:'check',...box,checked:true}
let writes=[],checked=false,toggles=0
const api={checkbox:true,elements:async()=>[field,{...box,checked}],set:async(_,text)=>writes.push(text),
  press:async()=>{toggles++;return {actionID:'first'}}}
const runBatch=steps=>batch.execute({op:'run',steps},api,signal)
const combo={role:'AXComboBox',name:'Query'}
const comboStep={op:'set',...combo,text:'hello'}
await assert.rejects(runBatch([comboStep]),/text_field_required/)
const comboWrites=[]
const comboResult=await batch.execute({op:'run',steps:[comboStep]},{
  editableCombo:true,elements:async()=>[{...combo,ref:'combo'}],
  set:async(item,text)=>{comboWrites.push([item.ref,text])}
},signal)
assert.ok(comboResult.ok)
assert.deepEqual(comboWrites,[['combo','hello']])
{
const node=(role,name,...bounds)=>({role,name,bounds})
const grid=[node('AXCell','B',60,23,20,13),node('AXCell','20',95,23,20,13),
  node('AXCell','10',95,3,20,13),node('AXCell','A',60,3,20,13)]
const card=node('AXRow','Selected entry',50,0,100,20)
const read={op:'read',mode:'rows',as:'first',limit:1}
const scope={op:'read',role:'AXCell',as:'values',within:{role:'AXRow',contains:'Selected'}}
const collect=(items,steps)=>batch.execute({op:'run',steps},{elements:async()=>items},signal)
const result=await collect([card,...grid],[read,scope])
assert.deepEqual(result.observations[0],{as:'first',rows:[['A','10']],omitted:1})
assert.deepEqual(result.observations[1].items.map(e=>e.name),['10','A'])
const ambiguous=await collect([card,card,...grid],[read,scope])
assert.equal(ambiguous.error,'ambiguous_container')
assert.equal(ambiguous.observations.length,1)
await assert.rejects(runBatch([set,{...scope,within:{role:'AXRow'}}]),/invalid_container/)
assert.deepEqual(writes,[])
}
await assert.rejects(runBatch([set,{op:'press',name:'Submit',contains:'submit'}]),/invalid_contains/)
{
  const items=[{role:'AXStaticText',name:'Options'},{role:'AXButton',name:' Options \ue017',ref:'a'},
    {role:'AXLink',name:'Other destination',ref:'b'},{role:'AXTextField',name:'Input',ref:'c'}]
  const hits=[]
  const run=step=>batch.execute({op:'run',steps:[step]},{
    elements:async()=>items,press:async x=>{hits.push(x.ref)},set:async x=>{hits.push(x.ref)}
  },signal)
  assert.ok((await run({op:'press',name:'Options'})).ok)
  assert.ok((await run({op:'press',contains:'destination'})).ok)
  assert.ok((await run({op:'set',name:'Input',text:'abc'})).ok)
  items.push({role:'AXButton',name:'Options \ue021',ref:'d'})
  assert.equal((await run({op:'press',name:'Options'})).error,'ambiguous_element')
  assert.equal((await run({op:'press',contains:'Opt'})).error,'ambiguous_element')
  assert.equal((await run({op:'press',name:'Opt'})).error,'element_missing')
  assert.deepEqual(hits,['a','b','c'])
}
await assert.rejects(runBatch([set,{...check,checked:'true'}]),/checkbox_state_required/)
assert.deepEqual(writes,[])
const timeout=await runBatch([set,{...check,ms:110,stableMs:0},set])
assert.equal(timeout.error,'element_timeout')
assert.equal(timeout.step,2)
assert.equal(timeout.partial.actionID,'first')
assert.equal(toggles,1)
assert.deepEqual(writes,['value'])
checked=true
assert.deepEqual(await runBatch([check,{op:'wait',role:'AXCheckBox',contains:'ncl',checked:true}]),{ok:true,done:1,skipped:1})
assert.equal(toggles,1)
checked=undefined
assert.equal((await runBatch([check])).error,'unknown_checkbox_state')
assert.equal(toggles,1)
console.log('PASS preflight, no toggle retry on timeout, desired state skip and unknown state refusal')
let scans=0,actions=0
const hydration={
  ...api,
  elements:async()=>[{...box,ref:'ref'+(++scans),checked:scans===1||actions===1}],
  press:async()=>{actions++;return {actionID:'toggle'}}
}
const hydrated=await batch.execute({op:'run',steps:[{...check,stableMs:70,ms:1200}]},hydration,signal)
assert.deepEqual(hydrated,{ok:true,done:1,skipped:0})
assert.equal(actions,1)
console.log('PASS unstable initial checkbox state ignored, new references accepted while state stays stable')
