import {register} from './plugin.mjs'
import {Page} from './virtual.mjs'
import assert from 'node:assert/strict'
let vision,desktop=false,pairs=0,closed=0,listener,lastRequest
const ctx={effect(){},on(event,f){if(event==='llm/stream')listener=f},
 attachments:{saveImage:async()=>({id:'frame'})},
 llm:{resolveModelInfo:async()=>({inputModalities:['image']}),prepareCall:async()=>({
  config:{},inputModalities:['image'],async *stream(r){lastRequest=r;yield {type:'finish',reason:{kind:'stop'}}}
 })},tools:{register:t=>{if(t.name==='vision')vision=t}}}
const call=async(action,args={})=>JSON.parse(await vision.execute({action,...args},{agent:{session:{id:'fixture'},options:{provider:'mock',model:'test'}}}))
const page=new Page('test',async method=>{
 if(method==='DOMSnapshot.captureSnapshot')return {documents:[{scrollOffsetX:10,scrollOffsetY:80,nodes:{backendNodeId:[9]},layout:{nodeIndex:[0],bounds:[[110,120,40,20]]}}]}
 if(method==='Accessibility.enable')return {}
 if(method==='Accessibility.getFullAXTree')return {nodes:[{role:{value:'button'},backendDOMNodeId:9,description:{value:'submit'}},{role:{value:'StaticText'},name:{value:'hello'},backendDOMNodeId:10}]}
 if(method==='DOM.scrollIntoViewIfNeeded')throw Error('DOM.scrollIntoViewIfNeeded Node does not have a layout object')
 throw Error('unexpected '+method)
})
page.capture=async()=>({png:Buffer.from('fixture'),imageID:'test',version:'frame',size:[400,200],pixels:[0,0,400,200],imageSize:[400,200]})
register(ctx,{defineTool:t=>t,isAgentLoopRequest:()=>true,createUserMessage:v=>v},'fixture',async()=>({page,async open(){},async close(){}}),async(_,{op})=>{
 if(op==='status')return {mode:'window',features:['pair.v1'],session:'s',active:true,desktop}
 if(op==='visual-pair')pairs++
 if(op==='visual-close')closed++
 return {window:42,granted:true,desktop}
}, async()=>({windows:[1,42].map(window=>({pid:33,app:"Demo",window}))}),
async()=>({pid:22,stdin:{end(){}},once(){}}))
assert.equal((await call('connect',{window:1})).error,'window_not_shared')
assert.equal(closed,1)
assert.equal((await call('status')).connected,false)
assert.equal((await call('connect',{window:42})).connected,true)
assert.deepEqual((await call('windows')).windows.map(w=>w.window),[1,42])
await call('disconnect')
desktop=true
assert.equal((await call('connect',{window:42})).error,'source_mismatch')
assert.equal(pairs,2)
assert.equal((await call('virtual')).firstView,'next_agent_request')
const messages=[]
await Array.fromAsync(listener({sessionId:'fixture',provider:'mock',model:'test',messages},()=>{throw Error('missing frame')}))
assert.equal(lastRequest.messages.at(-1).content.at(-1).type,'image')
assert.match(lastRequest.messages.at(-1).content[0].text,/auto-view.*check started.*not during generation/)
assert.equal(messages.length,0)
assert.equal((await call('status')).stats.attached,1)
assert.equal((await call('elements')).length,1)
const items=await call('elements',{bounds:true,includeText:true})
assert.equal(items.length,2)
assert.equal(items[0].description,'submit')
assert.deepEqual(items[0].bounds,[100,40,40,20])
assert.equal(items[1].bounds,null)
assert.equal((await call('act',{op:'click',ref:items[0].ref})).error,'stale_ref')
assert.equal((await call('batch',{steps:JSON.stringify([{op:'type',ref:'@unknown'}])})).error,'stale_ref')
await call('disconnect')
console.log('PASS exact window, display, first view, stable history, bounds, text, stale refs')
