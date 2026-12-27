import test from 'node:test'
import assert from 'node:assert/strict'
import {Journal,observe} from '../context.mjs'

const scan=(...names)=>({complete:true,items:names.map(name=>({role:'AXLink',name,ref:'@1'}))})
test('multiset, reorder, scope changes and incomplete scans',()=>{
  const j=new Journal(),s=scan('a','a','b'),{snapshot:since}=j.record(s)
  assert.ok(j.record(s,{since}).sameRows)
  assert.ok(j.record(scan('b','a','a'),{since}).reordered)
  assert.deepEqual(j.record(scan('a','b'),{since}).removed,[['AXLink','a']])
  assert.equal(j.record(s,{since,filter:{role:'AXLink'}}).items.length,3)
  assert.equal(j.record({...s,complete:false},{since}).items.length,3)
  assert.equal(j.recall({snapshot:since,filter:{limit:1}}).next,1)
  for(let i=0;i<64;i++)j.record(s)
  assert.throws(()=>j.get(since),/snapshot_expired/)
})
test('raw chunks preserve supplementary characters and long observations',()=>{
  const j=new Journal(),name='😀'.repeat(4000)
  const {snapshot,clipped,observationsStored}=j.record(scan(name),{},undefined,[name])
  assert.ok(clipped)
  assert.equal(observationsStored,1)
  let offset=0,body=''
  do{
    const {chunk,next}=j.recall({snapshot,raw:true,offset})
    assert.ok(chunk.isWellFormed())
    body+=chunk
    offset=next
  }while(offset)
  assert.equal(JSON.parse(body).rows[0][1],name)
  assert.equal(JSON.parse(body).observations[0],name)
})
test('until rescans on quiet polls and always unsubscribes',async()=>{
  const calls=[]
  const read=async q=>{
    calls.push(q.op)
    if(q.op==='ax')return scan(calls.length===1?'other':'Oslo')
    if(q.op==='subscribe')return {subscription:'s'}
    if(q.op==='next')return {cursor:0}
  }
  const args={until:[{role:'AXLink',name:'no'},{role:'AXLink',contains:'Os'}]}
  const signal=new AbortController().signal
  assert.deepEqual((await observe(read,args,signal)).outcome,{index:1,item:['AXLink','Oslo']})
  assert.deepEqual(calls,['ax','subscribe','next','ax','unsubscribe'])
  assert.ok((await observe(read,args,signal,true)).outcome.skipped)
  assert.ok((await observe(async()=>scan('other'),{...args,timeoutMs:1},signal)).outcome.timeout)
})
