// Local IPC fixture, real DSH LLM and attachment storage. Optional --chrome runs an isolated headless browser on about:blank.
const fs=require('node:fs'),net=require('node:net'),path=require('node:path'),assert=require('node:assert/strict')
const {once}=require('node:events'),{pathToFileURL}=require('node:url')
const root='/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai'
async function run(){
 const load=name=>import(pathToFileURL(path.join(root,name,'lib/index.js')).href)
 const dir=path.dirname(path.resolve(process.argv[3]||__filename))
 const {register}=await import(pathToFileURL(path.join(dir,'plugin.mjs')).href)
 const {splitVirtual}=await import(pathToFileURL(path.join(dir,'views.mjs')).href)
 const png=fs.readFileSync(path.join(__dirname,'./fixture.png'))
 const size=[png.readUInt32BE(16),png.readUInt32BE(20)]
 const {frame,overview}=await splitVirtual({size,imageSize:size,png},[0,0,.5,.5],1024)
 const {Context}=await load('cordis')
 const {LocalAttachmentStore}=await load('dsh-attachment-local')
 const {defineTool}=await load('dsh-tools')
 const {LlmAdapter,LlmRuntime,markAgentLoopRequest,isAgentLoopRequest,createUserMessage}=await load('dsh-llm')
 const ctx=new Context(),tools=new Map(),requests=[]
 const home=path.resolve(process.argv[2])
 fs.mkdirSync(home,{recursive:true})
 new LocalAttachmentStore(ctx,{dshHome:home})
 new LlmRuntime(ctx)
 ctx.reflect.provide('tools',{register:t=>tools.set(t.name,t)})
 class Local extends LlmAdapter{
   async resolveModel(provider,id){return {provider,id,name:id,inputModalities:['text','image']}}
   async *stream(r){requests.push(r);this.arrival=performance.now();await this.duringStream?.();yield {type:'finish',reason:{kind:'stop'}}}
 }
 const adapter=new Local()
 ctx.llm.registerAdapter(['mock'],adapter)
 const tmp=fs.mkdtempSync('/private/tmp/gsh-api-'),socket=tmp+'/fixture.sock'
 let seq=1,images=0
 const session='test',signal=new AbortController().signal
 const server=net.createServer(c=>c.once('data',buf=>{
   const q=JSON.parse(buf),version='v'+seq
   let result={granted:true,client:'test'},bytes
   if(q.op==='status')result={active:true,mode:'window',features:['pair.v1'],session,seq,actionSeq:seq,captureEpoch:1,vision:{version},content:seq,size}
   if(q.op==='image'){
     images++
     bytes=q.rect?frame.png:overview
     result={session,version,captureEpoch:1,encoding:'png',bytes:bytes.length,size,
       imageSize:[bytes.readUInt32BE(16),bytes.readUInt32BE(20)],imageID:'img'+images,
       pixels:q.rect?frame.pixels:[0,0,...size]}
   }
   if(q.op==='events')result={seq,gap:false,events:[{seq,kind:'change',version,content:seq,pixels:[600,0,64,64]}]}
   c.write(JSON.stringify({ok:true,result})+'\n');c.end(bytes)
 }))
 server.listen(socket)
 await once(server,'listening')
 let browser
 try{
   const real=process.argv.includes('--chrome')
   if(real&&process.env.CODEX_SANDBOX==='seatbelt')throw Error('Headless Chrome requires unrestricted macOS registration')
   const open=real?async()=>browser=await (await import(pathToFileURL(path.join(dir,'virtual.mjs')).href)).launchBrowser():undefined
   ctx.plugin({name:'offline',apply(c){register(c,{defineTool,createUserMessage,isAgentLoopRequest},socket,open)}})
   await new Promise(r=>setTimeout(r,60))
   const options={provider:'mock',model:'test'}
   const control=async(action,extra={})=>JSON.parse(await tools.get('vision').execute({action,...extra},{agent:{session:{id:'test'},options},signal}))
   const messages=Object.freeze([createUserMessage({source:{kind:'fixture'},content:[{type:'text',text:'inspect'}]})])
   async function step(n){
     const call=await ctx.llm.prepareCall(options,signal)
     await Array.fromAsync(call.stream(markAgentLoopRequest(Object.freeze({...call.config,sessionId:'test',messages,signal}))))
     assert.equal(requests.at(-1).messages.at(-1).content.filter(c=>c.type==='image').length,n)
     assert.equal(messages.length,1)
   }
   if(real){
     const ready=await control('virtual')
     assert.ok(ready.connected,JSON.stringify(ready))
     if(process.argv.includes("--program")){
       await require("./program-chrome.cjs")({browser,control,step,ctx,tools,options,signal,requests,load,adapter})
       return
     }
     if(process.argv.includes('--bench')){
       const bench=require('./latency.cjs')
       return await bench({browser,control,step,adapter,ctx,tools,options,signal})
     }
     await browser.page.call('Runtime.evaluate',{expression:"document.body.onclick=e=>{document.title=[e.clientX,e.clientY].join(',');document.body.style.background='blue'}"})
     await control('crop',{x:.25,y:.25,width:.5,height:.5,overview:true})
     await step(2)
     await new Promise(r=>setTimeout(r,1100))
     await step(0)
     const result=JSON.parse(await tools.get('hand').execute({commands:'click 250 250'},{agent:{session:{id:'test'},options},signal}))
     assert.equal(result.ok,true,JSON.stringify(result))
     await step(1)
     assert.equal((await browser.list())[0].title,'480,300')
     await control('disconnect')
     console.log('PASS DSH real Chrome overview, unchanged, crop click, new image')
     return
   }
   assert.ok((await control('connect')).connected)
   assert.equal((await control('crop',{x:0,y:0,width:.5,height:.5,overview:true})).overviewPending,true)
   await step(2)
   assert.match(requests[0].messages.at(-1).content[2].text,/img1/)
   for(let i=0;i<10;i++){seq++;await step(0)}
   assert.equal(images,2)
   await control('refresh');await step(1)
   const state=await control('status')
   assert.equal(state.stats.outside,10)
   assert.equal(state.stats.overviewImages,1)
   assert.equal(state.remaining,null)
   assert.equal(requests.length,12)
   await control('disconnect')
   console.log('PASS DSH',state.pluginVersion,'12 requests, 10 outside skips, 3 PNG attachments, one-shot overview, stable history')
 }finally{
   if(browser&&!browser.closed)await browser.close()
   server.close();await once(server,'close');fs.rmdirSync(tmp)
   await ctx.dispose?.()
 }
}
run().catch(e=>{console.error(e);process.exitCode=1})
