import test from 'node:test'
import assert from 'node:assert/strict'
import {screenSteps} from '../screen.mjs'
import {perform} from '../client.mjs'
const frame={imageID:'image',captureEpoch:3,imageSize:[100,50],pixels:[10,5,200,100],size:[400,200]}
const signal=new AbortController().signal

test('click, wheel and motion use the same 0..1000 crop',()=>{
  assert.deepEqual(screenSteps({x:0,y:0,dy:60},frame),[{op:'scroll',x:10/400,y:5/200,delta:-60}])
  assert.deepEqual(screenSteps({x:0,y:0,toX:1000,toY:1000},frame)[0].steps,[
    {op:'down',x:10/400,y:5/200},{op:'move',x:209.5/400,y:104.5/200,ms:420},{op:'up'}])
  assert.throws(()=>screenSteps({x:1001,y:0},frame),/outside/)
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
  assert.equal(calls[0].imageID,undefined)
  assert.equal(calls[1].key,'cmd+a')
  assert.equal(calls[2].text,text)
  assert.ok(calls.every(q=>q.captureEpoch===3))
  assert.equal((await perform(c,'screen',{x:1,y:2},signal)).done,1)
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
test('a repaint does not veto click, scroll or drag',async()=>{
  const calls=[]
  const c={binding:{raw:()=>frame},async read(q){calls.push(q);return {result:'dispatched'}}}
  for(const args of [{x:850,y:920},{dy:60},{x:0,y:0,toX:900,toY:800}]){
    await perform(c,'screen',args,signal)
  }
  assert.deepEqual(calls.map(q=>q.op),['click','scroll','flow'])
  assert.ok(calls.every(q=>q.imageID===undefined && q.strict===undefined))
})
