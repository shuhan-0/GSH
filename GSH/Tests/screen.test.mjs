import test from 'node:test'
import assert from 'node:assert/strict'
import {screenSteps} from '../screen.mjs'
import {perform} from '../client.mjs'
const frame={imageID:'image',captureEpoch:3,imageSize:[100,50],pixels:[10,5,200,100],size:[400,200]}
const signal=new AbortController().signal

test('click and wheel use Swift image mapping, motion uses cropped pixel centers',()=>{
  assert.deepEqual(screenSteps({x:0,y:0,dy:60},frame),[{op:'scroll',imageID:'image',x:0,y:0,delta:-60}])
  assert.deepEqual(screenSteps({x:0,y:0,toX:99,toY:49},frame)[0].steps,[
    {op:'down',x:11/400,y:6/200},{op:'move',x:209/400,y:104/200,ms:420},{op:'up'}])
  assert.throws(()=>screenSteps({x:100,y:0},frame),/outside/)
  assert.throws(()=>screenSteps({x:0,y:0,toX:3},frame),/point_required/)
  assert.throws(()=>screenSteps({x:1,y:2,key:'enter\nclick 1 2'},frame),/invalid_key/)
  assert.deepEqual(screenSteps({}),[])
})
test('replacement stays literal and a failed dispatch stops the sequence',async()=>{
  const text='漢字\nclick 0 0\n"key enter"',calls=[]
  const c={binding:{raw:()=>frame},client:'c',async read(q){
    calls.push(q)
    if(q.op==='type')throw Error('timeout')
    return {result:'dispatched'}
  }}
  const r=await perform(c,'screen',{x:1,y:2,replace:true,text,key:'enter'},signal)
  assert.equal(r.done,2)
  assert.equal(r.partial.actionID,calls[2].action_id)
  assert.deepEqual(calls.map(q=>q.op),['click','key','type'])
  assert.equal(calls[0].imageID,'image')
  assert.equal(calls[1].key,'cmd+a')
  assert.equal(calls[2].text,text)
  assert.ok(calls.every(q=>q.captureEpoch===3))
  await assert.rejects(perform(c,'screen',{x:1,y:2},signal),/refresh_view_first/)
})
test('batch resolves each fresh ref and refuses a nonunique or incomplete tree',async()=>{
  const items=[{role:'AXTextField',name:'Query',ref:'a'},{role:'AXButton',name:'Search',ref:'b'}]
  const sent=[]
  let complete=true
  const c={binding:{raw:()=>null},async read(q){
    if(q.op==='ax')return {items,complete}
    sent.push(q.ref)
    return {result:'dispatched'}
  }}
  const r=await perform(c,'gsh',{op:'run',steps:[{op:'set',name:'Query',text:'x'},{op:'press',contains:'ear'}]},signal)
  assert.equal(r.done,2)
  items.push({...items[1],ref:'other'})
  assert.equal((await perform(c,'gsh',{op:'press',name:'Search'},signal)).error,'ambiguous_element')
  complete=false
  assert.equal((await perform(c,'gsh',{op:'press',name:'Search'},signal)).error,'incomplete_ax')
  assert.deepEqual(sent,['a','b'])
})
test('explicit image guards click and scroll natively and preflights drag',async()=>{
  const calls=[]
  const c={binding:{raw:()=>({...frame,version:'current'})},async read(q){
    calls.push(q)
    if(q.op==='status')return {active:true,vision:{version:c.version},captureEpoch:3}
    return {result:'dispatched'}
  }}
  function act(args){
    c.needsView=false
    return perform(c,'screen',{imageID:'image',...args},signal)
  }
  await act({x:1,y:2})
  await act({dy:10})
  assert.ok(calls.length===2&&calls.every(q=>q.strict===true))
  const drag={x:1,y:2,toX:3,toY:4}
  await assert.rejects(act(drag),/stale_image/)
  c.version='old'
  await assert.rejects(act(drag),/stale_image/)
  c.version='current'
  await act(drag)
  assert.deepEqual(calls.slice(2).map(q=>q.op),['status','status','status','flow'])
  assert.equal(calls.at(-1).revision,undefined)
})
