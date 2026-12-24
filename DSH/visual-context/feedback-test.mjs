import {bindTail} from './tail.mjs'
import assert from 'node:assert/strict'
let version='v1',actionSeq=0,time=0
const args={sessionId:'dsh',provider:'mock',model:'test'}
const b=bindTail({...args,session:'native',agentSession:'dsh',path:'test',now:()=>time,
  store:{saveImage:async()=>({})},read:async(_,q)=>q.op==='status'?
    {session:'native',active:true,vision:{version},actionSeq,captureEpoch:1}:
    {session:'native',version,png:Buffer.alloc(0),captureEpoch:1}})
async function step(expected){
 const f=await b.sample(args)
 assert.equal(f?.version,expected)
 f?.begin();f?.commit()
}
await step('v1')
time=20;version='v2';await step(undefined)
actionSeq++;await step('v2')
actionSeq++;await step(undefined)
time=40;version='v3';await step('v3')
b.refresh();await step('v3')
console.log('PASS throttle passive animation, immediate post-action feedback, late change, forced refresh')
