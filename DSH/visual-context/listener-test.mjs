import assert from 'node:assert/strict'
import {setTimeout as sleep} from 'node:timers/promises'
import {listen} from './listener.mjs'
import {Program} from './program.mjs'
const p=new Program(),controller=new AbortController(),signal=controller.signal
const active=new Map()
let n=0,actions=0
async function rpc(q,s){
  if(q.op==='subscribe'){
    assert.equal(q.minDelta,8)
    active.set(++n,{x:q.rect[0]})
    return {subscription:n}
  }
  if(q.op==='unsubscribe'){active.delete(q.subscription);return}
  const item=active.get(q.subscription)
  return new Promise((resolve,reject)=>{
    s.addEventListener('abort',()=>reject(s.reason),{once:true})
    item.change=()=>resolve({cursor:q.since+1,remainingMs:5000})
  })
}
const io={elements:async()=>[{role:'button',name:'ok'}],press:async()=>actions++}
for(const [name,x] of [['a',0],['b',.5],['c',.5]]){
  await p.execute({op:'save',name,duringStream:true,when:{role:'button',name:'ok'},region:[x,0,.5,1]},io,signal)
}
async function* stream(){
  assert.equal(active.size,2)
  const first=[...active.values()].find(v=>!v.x)
  first.change()
  await sleep(10)
  first.change()
  await sleep(10)
  assert.equal(actions,1)
  assert.deepEqual(p.list().map(i=>i.wakes),[2,0,0])
  controller.abort()
  yield {type:'finish'}
}
for await(const chunk of listen(stream(),p,io,{rpc,signal}))assert.equal(active.size,0)
assert.equal(active.size,0)
console.log('PASS deduplicated subscription, independent region wake, no repeat, abort and release')
