import assert from 'node:assert/strict'
import {backgroundWindow,createBus} from './cooperation.mjs'
const bus=createBus()
const log=[],gate=Promise.withResolvers(),started=Promise.withResolvers()
const target={pid:1,window:10,channel:'a',async send(commands){
  log.push(commands)
  if(commands==='move 1 2'){started.resolve();await gate.promise}
  return {ok:true}
}}
const submit=(b,author,...groups)=>b.submit({base:b.snapshot().version,author,groups})
const a=bus.behavior(target)
submit(a,'A','move 1 2','key x')
const running=a.run()
await started.promise
const base=a.snapshot().version
assert.equal(a.snapshot().active.author,'A')
a.submit({base,author:'B',groups:['key z'],mode:'append'})
assert.throws(()=>a.submit({base,author:'C',groups:['key y']}),/stale_plan/)
assert.throws(()=>submit(a,'C','click 1 2','bad'),/invalid_command/)
assert.equal(a.snapshot().pending.length,2)
submit(a,'C','key c')
await assert.rejects(a.run(),/already_running/)

const peers=[
  {pid:1,window:20,channel:'b'}, // shared application
  {pid:2,window:10,channel:'c'}, // same window
  {pid:3,window:30,channel:'a'}  // one Studio
].map((t,i)=>{
  const b=bus.behavior({...target,...t})
  submit(b,'peer','key '+i)
  return {b,result:b.run()}
})
submit(peers[0].b,'fix','key f')
peers[2].b.cancel()
assert.equal((await peers[2].result).error,'cancelled')
const independent=bus.behavior({...target,pid:4,window:40,channel:'d'})
submit(independent,'other','key v')
assert.ok((await independent.run()).ok)
assert.deepEqual(log,['move 1 2','key v'])
gate.resolve()
assert.equal((await running).done,2)
assert.ok((await peers[0].result).ok)
assert.ok((await peers[1].result).ok)
assert.deepEqual(log.slice(2).sort(),['key 1','key c','key f'])

// Real hand compiler and dispatch, fixture IPC only.
const binding={path:'socket',session:'S',pid:7,window:73,client:'fixture'}
const sent=[]
let scope='background'
const rpc=async(path,q)=>{
  assert.equal(path,binding.path)
  assert.equal(q.session,'S')
  if(q.op==='status')return {session:'S',features:['background-window.v1']}
  if(q.op==='hand-status')return {scope,granted:true,desktop:true,window:99}
  assert.equal(q.window,73)
  assert.equal(q.backgroundPID,7)
  assert.equal(q.desktop,undefined)
  sent.push(q)
  return {result:q.op==='key'?'unknown':'dispatched'}
}
const endpoint=await backgroundWindow(binding,undefined,rpc)
const task=bus.behavior(endpoint)
submit(task,'A','click 320 750\ndrag 250 100 500 900','key enter','type no')
const failure=await task.run()
assert.equal(failure.done,1)
assert.equal(failure.partial.error,'unknown')
assert.equal(task.snapshot().closed,true)
assert.deepEqual(sent.map(q=>q.op),['click','flow','key'])
assert.equal(sent[0].x,.32)
assert.equal(sent[1].steps[1].y,.9)
scope='foreground'
const mismatch=bus.behavior(endpoint)
submit(mismatch,'B','scroll -100')
assert.equal((await mismatch.run()).error,'background_control_required')
assert.equal(sent.length,3)
await assert.rejects(backgroundWindow(binding,undefined,async()=>({session:'S'})),/unsupported/)
const waiting=bus.behavior(target)
submit(waiting,'late','wait 5000','key x')
const pending=waiting.run()
bus.close()
assert.equal((await pending).error,'cancelled')
assert.ok(!log.includes('key x'))
console.log('PASS handoff, resource conflicts, independent dispatch, cancellation, window targeting, no replay')
