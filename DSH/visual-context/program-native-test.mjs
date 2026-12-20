import assert from 'node:assert/strict'
import {register} from './plugin.mjs'
const handlers={},tools={},log=[]
const ctx={effect(){},on:(k,f)=>handlers[k]=f,tools:{register:t=>tools[t.name]=t},llm:{resolveModelInfo:async()=>({inputModalities:['image']})}}
register(ctx,{defineTool:t=>t},'fixture',undefined,async(_,q)=>{
  log.push(q)
  if(q.op==='status')return {mode:'window',active:true,session:'N',features:['pair.v1']}
  if(q.op==='ax')return {complete:true,items:[{name:'关闭',role:'button',ref:'@fresh'}]}
  if(['press','key'].includes(q.op))return {result:'dispatched'}
  return {granted:true,client:'fixture',window:12}
})
const agent={session:{id:'1'},options:{model:'test',provider:'test'}}
const call=a=>tools.gsh.execute(a,{agent})
const vision=action=>tools.vision.execute({action},{agent})
await vision('connect')
const step=turn=>handlers['agent/pre-step']({agent,turn},()=>{})
step(1)
await call({op:'save',name:'test',steps:[{op:'press',role:'button',name:'关闭'},{op:'hand',commands:'key enter'}]})
step(1)
assert.equal((await call({op:'run',name:'test'})).done,2)
assert.equal(log.find(q=>q.op==='press').ref,'@fresh')
assert.equal(log.filter(q=>q.op==='key').length,1)
step(2)
assert.deepEqual((await call({op:'list'})).presets,[])
await vision('disconnect')
console.log('PASS simulated native AX press + key, turn isolation')
