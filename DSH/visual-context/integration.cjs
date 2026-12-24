// Use the installed DSH libraries with an isolated attachment store. No live agent or provider.
const path=require("node:path"),{pathToFileURL}=require("node:url"),fs=require("node:fs"),assert=require('node:assert/strict')
const root='/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai';
async function run(){
 if(process.env.CODEX_SANDBOX==='seatbelt'){
   console.log('Restricted macOS session: running offline DSH checks, skipping Studio and Chrome.')
   require('./offline.cjs')
   return
 }
 const load=(key)=>import(pathToFileURL(path.join(root,"dsh-"+key,"lib/index.js")).href)
 const {LocalAttachmentStore}=await load('attachment-local'),{LocalFileSystem}=await load("fs-local"),tools=await load("tool-fs");
 let tool,hand
 const home=path.resolve(process.argv[2])
 fs.mkdirSync(home,{recursive:true,mode:0o700})
 let modalities=["text"]
 const {Context}=await import(pathToFileURL(path.join(root,"cordis/lib/index.js")).href)
 const ctx=new Context()
 const {LlmAdapter,createUserMessage,markAgentLoopRequest,LlmRuntime}=await load('llm')
 const store=new LocalAttachmentStore(ctx,{dshHome:home})
 const history=Object.freeze([createUserMessage({source:{kind:'fixture'},content:[{type:'text',text:'check'}]})])
 const {rpc}=await import(pathToFileURL(path.join(__dirname,"tail.mjs")).href)
 const {defineTool}=await load("tools")
 const {install}=await import(pathToFileURL(path.join(__dirname,'plugin.mjs')).href)
 new LlmRuntime(ctx)
 ctx.reflect.provide('tools',{register:t=>{if(t.name==='hand')hand=t;else tool=t}})
 const efforts=[]
 let count=0
 class Mock extends LlmAdapter {
   async resolveModel(provider,id){return {provider,id,name:id,reasoning:{defaultEffort:'high',efforts:[{id:'high',name:'High'},{id:'low',name:'Low'}]},inputModalities:['image','text']}}
   async *stream(r){efforts.push(r.reasoningEffort);assert.equal(r.provider,'mock');if(!count)console.log(r.messages.at(-1).content[0].text);count++;yield {type:'test',n:r.messages.length};const usage={inputTokens:100,outputTokens:5,totalTokens:145,cacheReadTokens:40}
     if(count%3!==0){yield {type:'usage',usage:{inputTokens:10}};yield {type:'usage',usage}}
     yield {type:'finish',reason:{kind:'stop'},...(count%3===1?{}:{usage})}}
 }
 ctx.llm.registerAdapter(['mock'],new Mock())
 const app=require('node:child_process').spawn(process.env.GSH_FIXTURE??path.resolve(__dirname,'../../build/tests/GSH Studio.app/Contents/MacOS/GSHInspector'),['--offscreen','--isolated'])
 let socket,session
 try {
 const line=await require('node:readline').createInterface({input:app.stdout})[Symbol.asyncIterator]().next()
 if(line.done||!line.value?.startsWith('SOCKET '))throw Error('Studio did not return a socket during startup')
 socket=line.value.slice(7)
 assert.equal(path.basename(socket),'shell-'+app.pid+'.sock')
 const status=await rpc(socket,{op:'status'})
 assert.ok(status.exercise && status.mode==='lab')
 session=status.session

 const {register}=await import(pathToFileURL(path.join(path.dirname(process.argv[3]||__filename),'plugin.mjs')).href)
 const {isAgentLoopRequest}=await load('llm')
 ctx.plugin({name:'pair-test',apply(c){register(c,{defineTool,createUserMessage,isAgentLoopRequest},socket)}})
 await new Promise(r=>setTimeout(r,100))
 const signal=new AbortController().signal
 const input=async(commands,id='lab')=>JSON.parse(await hand.execute({commands},{agent:{session:{id},options:{provider:'mock',model:'test'}},signal}))
 const control=async(action,opts={},id='lab')=>JSON.parse(await tool.execute({action,...opts},{agent:{session:{id},options:{provider:'mock',model:'test'}},signal}))

 async function runStep(id='lab'){
   const call=await ctx.llm.prepareCall({provider:'mock',model:'test'},signal)
   const chunks=await Array.fromAsync(call.stream(markAgentLoopRequest(Object.freeze({...call.config,sessionId:id,messages:history,signal}))))
   assert.equal(chunks[0].type,'test',JSON.stringify(chunks[0]))
   return chunks[0].n
 }
 const opening=await control('connect');assert.equal(opening.connected,true,JSON.stringify(opening))
 assert.equal((await control('record')).recording,true)
 assert.match(JSON.stringify(await control('control')),/input_unavailable/)
 assert.deepEqual((await control('crop',{x:0,y:0,width:.5,height:.5})).rect,[0,0,.5,.5])
 assert.match(await tool.execute({action:'refresh'},{agent:{session:{id:'wrong'}},signal}),/another_session/)
 assert.equal(await runStep(),2)
 assert.equal((await control('full')).rect,null)
 await control('level',{level:0})
 assert.equal(await runStep(),1)
 await control('level',{level:1})
 const wait=control('wait',{seconds:3})
 await new Promise(r=>setTimeout(r,300))
 await rpc(socket,{session,op:'set',name:'Filename',text:'May'})
 assert.equal((await wait).event,'change')
 assert.equal((await control('wait',{seconds:.2})).event,'timeout')
 assert.equal(count,2)
 await new Promise(r=>setTimeout(r,600))
 assert.equal(await runStep(),2)
 assert.equal((await rpc(socket,{op:'status'})).vision.subscriptions,0)
 const denied=await control('pace',{effort:'off',turns:2})
 assert.equal(denied.error,'unsupported_effort')
 assert.deepEqual(denied.available,['low'])
 assert.deepEqual((await control('status')).paceAvailable,['low'])
 assert.equal((await control('pace',{effort:'low',turns:2})).pace.remaining,2)
 assert.equal(count,3)
 await control('refresh')
 assert.equal(await runStep(),2)
 assert.equal(await runStep(),1)
 assert.equal(await runStep(),1)
 assert.deepEqual(efforts,['high','high','high','low','low','high'])
 const snapshot=await control('status')
 assert.equal(snapshot.pace,null)
 assert(snapshot.stats.pngBytes>0)
 assert.deepEqual(snapshot.stats.usage,{requests:5,reported:5,inputTokens:500,outputTokens:25,totalTokens:725,cacheReadTokens:200})
 console.log('PASS usage: attached, unchanged and paced turns, no charges inferred')
 console.log('PASS pace: one request per turn, unchanged and attached, restores effort')
 const native=await control('inspect')
 assert.match(fs.readFileSync(native.path,'utf8'),/"op":"set"/)
 console.log('PASS DSH runtime route, level, wait, timeout, no extra inference',await control('status'))
 const foreign=await control('status',{},'other')
 assert.equal(foreign.nativeBusy,true);assert.equal(foreign.owner,'lab')
 assert.equal((await control('disconnect',{},'other')).released,false)
 assert.equal((await control('connect',{},'other')).error,'another_session_paired')
 assert.deepEqual(await input("zoom 0 750 1000 1000"),{ok:true})
 const seen=[]
 for(const x of [180,500,810]){
   await rpc(socket,{session,op:"press",name:"Reset"})
   assert.deepEqual(await input("click "+x+" 450"),{ok:true})
   seen.push((await rpc(socket,{op:'status'})).status)
 }
 assert.deepEqual(seen.sort(),["BLOCKED","READY","RUNNING"])
 assert.deepEqual(await input("full"),{ok:true})
 console.log('PASS offscreen Studio cropped hand clicks reached shuffled controls')
 const ids=['side-a','side-b']
 try{
   const sides=await Promise.all(ids.map(id=>control('virtual',{},id)))
   assert.ok(sides.every(s=>s.virtual),JSON.stringify(sides))
   assert.notEqual(sides[0].page,sides[1].page)
   for(const [i,id] of ids.entries()){
     assert.deepEqual((await control('pages',{},id)).map(p=>p.page),[sides[i].page])
     assert.equal((await control('select',{page:sides[1-i].page},id)).error,'page_missing')
     await control('record',{},id)
   }
   await Promise.all(ids.map(async(id,i)=>{
     assert.equal(await runStep(id),2)
     const file=await control('inspect',{},id)
     const trace=fs.readFileSync(file.path,'utf8')
     assert.ok(trace.includes(sides[i].page)&&!trace.includes(sides[1-i].page))
   }))
   await control('disconnect',{},ids[0])
   assert.equal((await control('status',{},ids[1])).connected,true)
   assert.equal((await control('status')).connected,true)
   assert.equal((await control('status')).stats.usage.requests,5)
   console.log('PASS native owner and two concurrent virtual sessions, separate pages, traces, usage and disconnect')
 }finally{await Promise.all(ids.map(id=>control('disconnect',{},id)))}
 assert.equal((await control('disconnect')).connected,false)
 assert.equal(await runStep(),1)
 const {form}=await import(pathToFileURL(path.join(__dirname,"form.mjs")).href)
 const server=require("node:http").createServer((req,res)=>{
   const pdf=req.url.match(/^\/([AB])\.pdf$/)
   if(pdf)return res.writeHead(200,{"Content-Type":"application/pdf"}).end(form(pdf[1]))
   res.setHeader("Content-Type","text/html; charset=utf-8")
   res.end(fs.readFileSync(path.join(__dirname,"fixture.html"),"utf8")+`<script>
   function show(){document.title=JSON.stringify([count,document.querySelector("input").value,scrollY,folder.textContent])}
   for(const e of ['click','input','scroll','pointerup'])document.addEventListener(e,show)
   show()</script>`)
 })
 await new Promise(resolve=>server.listen(0,"127.0.0.1",resolve))
 try{
   const url="http://127.0.0.1:"+server.address().port+"/"
   const v=await control('virtual',{url})
   assert.equal(v.virtual,true,JSON.stringify(v))
   await control("record")
   const nodes=await control("elements")
   const ref=nodes.find(x=>x.role==="button").ref
   assert.equal(await runStep(),2)
   const draw=commands=>control('sketch',{commands})
   const picture=await draw('rect 240 235 760 465\narrow 800 135 738 230\ntext 665 62 点击这里\nexport 150 55 900 475')
   assert.equal(picture.marks,3,JSON.stringify(picture))
   assert.ok(picture.attachment,JSON.stringify(picture))
   assert.equal(tool.output.render({},JSON.stringify(picture))[1].type,'image')
   fs.renameSync(picture.path,path.join(home,'sample.png'))
   assert.equal((await draw('undo\nrect 0')).error,'invalid_sketch_command')
   assert.equal((await control('status')).sketch.marks,3)
   console.log('PASS sketch, attachment, atomic commands, region export',picture.size)
   const moved=await control("act",{op:"drag",x:.12,y:.55,toX:.87,toY:.55,durationMs:420})
   assert.equal(moved.results[0].release,"sent")
   assert.equal(await runStep(),2)
   assert.equal((await draw('undo\nhide')).marks,2)
   assert.equal((await draw('clear')).marks,0)
   assert.equal((await control('status')).stats.drawErrors,undefined)
   const result=await control("batch",{steps:JSON.stringify([{op:"click",ref},{op:"scroll",x:.5,y:.5,pages:.7}])})
   assert.ok(result.results[1].scrollY[1]>0,JSON.stringify(result))
   assert.equal(await runStep(),2)
   const exported=await control("inspect")
   assert.equal(exported.frames,3,JSON.stringify(exported))
   const html=fs.readFileSync(exported.path,'utf8')
   assert.ok(html.includes(result.results[0].actionID))
   assert.equal((await control("stop-recording")).recording,false)
   if(process.env.GSH_TEST_REPLAY)fs.copyFileSync(exported.path,process.env.GSH_TEST_REPLAY)
   const field=nodes.find(x=>x.role==='textbox').ref
   const typed=await control('act',{op:'type',ref:field,text:"GSH"})
   assert.equal(typed.results[0].dispatched,true)
   const halted=await control('batch',{steps:JSON.stringify([{op:'click',ref:'@missing'},{op:'type',text:'never'}])})
   assert.equal(halted.stoppedAt,0)
   assert.equal(halted.results.length,0)
   const other=await control("open",{url})
   assert.notEqual(v.page,other.page)
   assert.equal((await control("select",{page:v.page})).page,v.page)
   assert.equal((await control("pages")).length,2)
   console.log("PASS DSH isolated Chrome pages, batch, action feedback",result)
   await control("select",{page:other.page})
   const observed=async()=>JSON.parse((await control("pages")).find(p=>p.page===other.page).title)
   assert.deepEqual(await input("zoom 0 600 1000 900"),{ok:true})
   assert.equal(await runStep(),2)
   assert.equal((await draw("oval 300 220 700 540\npen 50 40 220 110 350 220")).marks,2)
   assert.equal(await runStep(),2)
   assert.deepEqual(await input('click 500 380\ntype old\nkey cmd+a\ntype "蛋炒饭"\nfull'),{ok:true})
   assert.equal(await runStep(),2)
   assert.equal((await control("status")).stats.drawErrors,undefined)
   assert.deepEqual((await observed()).slice(0,3),[0,"蛋炒饭",0])
   assert.deepEqual(await input("click 500 350\ndrag 120 550 870 550 220\nscroll -250"),{ok:true})
   const outcome=await observed()
   assert.equal(outcome[0],1)
   assert.equal(outcome[2],250)
   assert.equal(outcome[3],"归档 · 1")
   assert.equal((await input("click 500 350","missing")).error,"connect_first")
   console.log("PASS hand crop, select-all, Unicode, full, click, drag and scroll",outcome)
   if(process.env.GSH_PDF_TEST){
     await control('disconnect')
     const out=path.resolve(process.env.GSH_PDF_TEST)
     fs.mkdirSync(out,{recursive:true})
     const monitor=path.join(out,'monitor')
     if(!fs.existsSync(monitor))require('node:child_process').execFileSync('/usr/bin/swiftc',
       ['-module-cache-path',path.join(out,'swift-cache'),path.join(__dirname,'monitor.swift'),'-o',monitor])
     const doc=async(action,label)=>{
       const r=await control(action,{url:url+label+'.pdf',width:1000,height:800})
       assert.ok(r.page,JSON.stringify(r))
       return r.page
     }
     const a=await doc("virtual","A"),b=await doc("open","B")
     assert.notEqual(a,b)
     const select=async page=>assert.equal((await control('select',{page})).page,page)
     const act=async(page,step)=>{
       await select(page)
       const r=await control('act',step)
       assert.equal(r.page,page)
       assert.ok(r.results?.[0]?.dispatched,JSON.stringify(r))
     }
     const sample=async page=>{await select(page);assert.equal(await runStep(),2)}
     await control("record")
     await new Promise(r=>setTimeout(r,1700))
     for(const [page,y] of [[a,390],[b,610]]){
       await select(page)
       assert.deepEqual(await input('click 500 '+y),{ok:true})
     }
     for(const [x,y] of [['AL','BR'],['PH','AV'],['AX','OX']]){
       await act(a,{op:'type',text:x})
       await act(b,{op:'type',text:y})
     }
     for(const page of [a,b])await act(page,{op:'key',key:'Backspace'})
     await new Promise(r=>setTimeout(r,250))
     await sample(a);await sample(b)
     await select(a);assert.deepEqual(await input('scroll 600 600 -680'),{ok:true})
     await new Promise(r=>setTimeout(r,400))
     await sample(a);await sample(b)
     const replay=await control('inspect')
     assert.equal(replay.frames,4)
     const html=fs.readFileSync(replay.path,'utf8')
     const data=JSON.parse(html.split('const data=')[1].split('\n')[0])
     const frames=data.rows.filter(r=>r.kind==='sample')
     assert.deepEqual(frames.map(r=>r.page),[a,b,a,b])
     assert.deepEqual(data.rows.filter(r=>r.kind==='attached').map(r=>r.sample),frames.map(r=>r.n))
     const files=frames.map((r,i)=>{
       const file=path.join(out,['A','B','A-scroll','B-after'][i]+'.png')
       fs.writeFileSync(file,Buffer.from(data.images[r.n],'base64'))
       return file
     })
     const ocr=require('node:child_process').execFileSync(path.join(out,'monitor'),['ocr',...files],{encoding:'utf8',timeout:120000}).trim().split('\n').map(line=>JSON.parse(line).join(' '))
     console.log('PDF readback',ocr)
     assert.match(ocr[0],/ALPHA/);assert.doesNotMatch(ocr[0],/BRAVO/)
     for(const i of [1,3]){assert.match(ocr[i],/BRAVO/);assert.doesNotMatch(ocr[i],/ALPHA|SECOND PAGE/)}
     assert.match(ocr[2],/SECOND PAGE A/)
     fs.copyFileSync(replay.path,path.join(out,'DSH-PDF.html'))
     console.log('PASS DSH PDF interleaved input, four attached frames, OCR and scroll isolation')
   }
 }finally{await control("disconnect");server.close()}
 } finally {
 if(session)await rpc(socket,{session,op:'finish-exercise'}).catch(()=>app.kill())
 else app.kill()
 }
}
run().catch(e=>{console.error(e);process.exitCode=1})
