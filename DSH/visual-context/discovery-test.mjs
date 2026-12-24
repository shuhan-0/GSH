import {sourceFor,matchWindows,windowAt} from './discovery.mjs'
import {register} from './plugin.mjs'
import assert from 'node:assert/strict'
const data={displays:[{display:8,main:true},{display:10}],display:[-1600,-100,1600,900],windows:[
 {window:41,app:'Preview',pid:7,bounds:[-1200,100,400,400]},
 {window:42,app:'Preview',pid:7,bounds:[-1600,-100,1600,900]},
 {window:50,app:'Safari浏览器',appName:'Safari',bundleID:'com.apple.Safari',onScreen:false,pid:3,bounds:[-1000,200,500,300]}
]}
assert.equal(sourceFor(data,{app:'safari'}).spec,'window:50:3')
assert.equal(sourceFor(data,{app:' Safari浏览器 '}).window,50)
assert.equal(sourceFor(data,{app:'com.apple.safari'}).window,50)
assert.equal(sourceFor(data,{window:50}).window,50)
assert.equal(matchWindows(data.windows,{app:'Safa'}).length,0)
assert.equal(windowAt({...data,windows:[...data.windows].reverse()},null,500,500).window,42)
assert.equal(sourceFor(data,{pid:7}).error,'multiple_windows')
assert.equal(sourceFor(data,{display:'main'}).spec,'display:8')
assert.equal(matchWindows(data.windows,{app:'Preview',pid:7}).length,2)
assert.throws(()=>sourceFor(data,{display:'main',window:42}),/choose_one_source/)
assert.throws(()=>sourceFor(data,{app:'Safari',window:42}),/window_unavailable/)
assert.equal(windowAt(data,null,1000,1000).window,42)
assert.equal(windowAt(data,null,500,500).window,42)
assert.equal(windowAt(data,[.25,.25,.25,.25],500,500).window,41)
let vision,last,targets=[]
register({effect(){},on(){},llm:{resolveModelInfo:async()=>({inputModalities:['image']})},tools:{register:t=>vision=t}},
 {defineTool:t=>t},'/tmp/shell.sock',undefined,async(path,q)=>{
   assert.equal(path,'/tmp/shell-99.sock')
   if(q.op==='status')return {active:true,session:'fixture',features:['pair.v1'],mode:'window',desktop:true}
   if(q.op==='windows')return data
   if(q.op==='request'){targets.push(q.window);assert.equal(q.scope,'background')}
   return {window:q.window,desktop:true,windowControl:true,client:'test',granted:true,axTrusted:true}
 },async()=>data,async(...args)=>{last=args.at(-1);return {pid:99,stdin:{end(){}},once(){}}})
const call=async(action,args={})=>JSON.parse(await vision.execute({action,...args},{agent:{session:{id:'test'},options:{provider:'fixture',model:'mock'}}}))
assert.equal((await call('windows',{pid:7})).windows.length,2)
assert.equal((await call('connect',{app:'Preview'})).error,'multiple_windows')
assert.equal(last,undefined)
assert.ok((await call('connect',{display:'10'})).connected)
assert.equal(last.spec,'display:10')
assert.equal((await call('windows',{app:'Safari'})).windows[0].onScreen,false)
await call('crop',{x:.25,y:.25,width:.25,height:.25})
assert.equal((await call('control',{x:500,y:500})).window,41)
assert.equal((await call('status')).rect,null)
assert.equal((await call('control',{x:500,y:500,window:42})).error,'choose_point_or_window')
await call('control')
assert.deepEqual(targets,[undefined,41,undefined])
await call('disconnect')
console.log('PASS direct selection, ambiguity, isolated socket, negative origin, overlap, crop, pin/reset')

// A single session switches windows without prompting or replaying input.
const actions=[],services={},agent={session:{id:"moving"},options:{provider:"test",model:"local"}}
let failLaunch=false
register({effect(){},on(){},tools:{register:t=>services[t.name]=t},llm:{resolveModelInfo:async()=>({inputModalities:['image']})}},
 {defineTool:t=>t},'/tmp/new.sock',undefined,async(path,q)=>{
   if(path==='/tmp/new.sock')throw Object.assign(Error("no manual share"),{code:"ENOENT"})
   const activeWindow=Number(path.match(/shell-(\d+)\.sock/)[1])
   actions.push([activeWindow,q.op])
   if(q.op==='status')return {active:true,mode:'window',features:['pair.v1'],session:'test'+activeWindow}
   if(q.op==='request')assert.equal(q.scope,'background')
   if(q.op==='subscribe')return {subscription:'fixture'}
   if(q.op==='next')return {cursor:1}
   if(q.op==='click')return {result:'dispatched'}
   return {window:activeWindow,desktop:false,client:'owned',axTrusted:true,granted:true,windowControl:true}
 },async()=>data,async(...a)=>{
   if(failLaunch)throw Error("first_frame_timeout")
   const activeWindow=a.at(-1).window
   return {pid:activeWindow,stdin:{end(){}},once(){}}
 })
const ask=async(action,opts={})=>JSON.parse(await services.vision.execute({action,...opts},{agent}))
assert.equal((await ask('connect')).windows.length,3)
for(const window of [41,42,50]){
 const state=await ask('connect',{window})
 assert.equal(state.control,'background',JSON.stringify(state))
 assert.equal((await ask('windows')).windows.length,3)
 assert.equal((await ask('connect',{window})).session,state.session)
 assert.equal((await ask('connect',{window:999})).error,'window_unavailable')
 failLaunch=true
 assert.equal((await ask('connect',{window:window===50?41:50})).error,'first_frame_timeout')
 failLaunch=false
 assert.equal((await ask('status')).session,state.session)
 const acted=JSON.parse(await services.hand.execute({commands:'click 200 200',after:'zoom 250 250 750 750'},{agent}))
 assert.equal(acted.observation,'pixels_changed')
 assert.deepEqual((await ask('status')).rect,[.25,.25,.5,.5])
}
await ask('disconnect')
assert.deepEqual(actions.filter(([,op])=>['request','click','visual-close'].includes(op)),[41,42,50].flatMap(id=>['request','click','visual-close'].map(op=>[id,op])))
console.log("PASS discovery without picker, switch, background hand, no duplicate control or replay")
