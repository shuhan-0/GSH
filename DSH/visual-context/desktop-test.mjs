import {register} from './plugin.mjs'
import assert from 'node:assert/strict'
import net from 'node:net'
import {once} from 'node:events'
import {mkdtempSync,rmdirSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {join} from 'node:path'
const dir=mkdtempSync(join(tmpdir(),'gsh-routing-'))
const path=process.platform==='win32'?'\\\\.\\pipe\\gsh-test-'+process.pid:join(dir,'test.sock')
let tool,connections=0
const requests=[]
const server=net.createServer(c=>c.once('data',b=>{
  const q=JSON.parse(b)
  const state={granted:true,client:"fixture",desktop:true,windowControl:true}
  let result=state
  if(q.op==="status")result={features:["pair.v1","desktop.v1"],active:true,mode:"window",session:"desktop-A"}
  else assert.equal(q.session,"desktop-A")
  if(q.op==="visual-pair")connections++
  if(q.op==="windows")result={windows:[{app:"Safari",window:38},{app:"Finder",window:40}]}
  if(q.op==="request"){requests.push(q);result={granted:true,window:q.window,axTrusted:true,targetFront:q.window!==38,windowReady:q.window===41}}
  c.end(JSON.stringify({ok:true,result})+'\n')
}))
try{
 server.listen(path)
 await once(server,"listening")
 register({effect(){},on(){},llm:{resolveModelInfo:async()=>({inputModalities:['image']})},tools:{register:t=>tool=t}},{defineTool:t=>t},path)
 const call=async(action,window,scope)=>JSON.parse(await tool.execute({action,window,scope},{agent:{session:{id:"fixture"},options:{provider:"mock",model:"test"}}}))
 assert.equal((await call('connect')).desktop,true)
 assert.equal((await call('windows')).windows[0].window,38)
 for(const id of [38,40,undefined])assert.equal((await call('control',id)).window,id)
 assert.equal((await call('control',-2)).error,'invalid_window')
 assert.deepEqual(requests.map(q=>q.window),[38,40,undefined])
 assert.ok(requests.every(q=>q.scope==='background'&&q.client==="fixture"))
 assert.equal((await call('control',38,'foreground')).ready,false)
 assert.equal((await call('control',40,'foreground')).ready,false)
 assert.equal((await call('control',41,'foreground')).ready,true)
 const background=await call('control',38,'background')
 assert.equal(background.ready,true)
 assert.ok(!('targetFront' in background || 'systemFront' in background))
 assert.equal(connections,1)
 const other=async(id,action,seconds)=>JSON.parse(await tool.execute({action,seconds},{agent:{session:{id},options:{provider:'mock',model:'test'}}}))
 assert.equal((await other('late','connect',.05)).timedOut,true)
 const second=other('second','connect',3),third=other('third','connect',3)
 await new Promise(r=>setTimeout(r,30))
 await call('disconnect')
 assert.equal((await second).connected,true)
 assert.equal((await other('viewer','status')).owner,'second')
 await other('second','disconnect')
 assert.equal((await third).connected,true)
 const takeover=async(id)=>JSON.parse(await tool.execute({action:'connect',takeover:true},{agent:{session:{id},options:{provider:'mock',model:'test'}}}))
 assert.equal((await takeover('fourth')).connected,true)
 assert.equal((await other('third','status')).owner,'fourth')
 assert.equal((await other('fourth','status')).idleSeconds,900)
 assert.equal((await other('fourth','idle',.2)).idleSeconds,.2)
 await new Promise(r=>setTimeout(r,130))
 await other('fourth','status')
 assert.equal((await other('fifth','connect',.15)).connected,true)
 await other('fifth','idle',0)
 assert.equal((await other('viewer','status')).idleRemaining,null)
 await other('fifth','disconnect')
 console.log('PASS takeover, status does not renew idle timer, queued handoff, disabled timeout')
 console.log('PASS timeout, FIFO, owner reporting, release')
 console.log('PASS simulated display session: list, pin Safari, change window, auto hit-test, no reconnect')
}finally{server.close();await once(server,'close');rmdirSync(dir)}

let vision,opens=0,closes=0,closed=false
register({effect(){},on(){},llm:{resolveModelInfo:async()=>({inputModalities:['image']})},
 tools:{register:t=>vision=t}},{defineTool:t=>t},path,async()=>{
   opens++;closed=false
   return {page:{id:String(opens)},get closed(){return closed},async open(){},async close(){closes++}}
 })
const virtual=async action=>JSON.parse(await vision.execute({action},{agent:{session:{id:'crash'},options:{provider:'mock',model:'fixture'}}}))
assert.equal((await virtual('virtual')).page,'1')
closed=true
assert.equal((await virtual('status')).error,'browser_closed')
assert.equal(opens,1)
assert.equal(closes,1)
assert.equal((await virtual('virtual')).page,'2')
closed=true
assert.equal((await virtual('virtual')).page,'3')
await virtual('disconnect')
assert.equal(closes,3)
console.log('PASS virtual process loss: release, report, no automatic replay, explicit reopen')
