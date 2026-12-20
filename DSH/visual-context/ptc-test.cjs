// Isolated host shell. Real DSH registry, validators, pipeline, subprocess and TypeScript worker.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict')
const {pathToFileURL}=require('node:url')
const root='/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai'
const load=n=>import(pathToFileURL(path.join(root,n,'lib/index.js')).href)
async function main(){
 const home=fs.mkdtempSync('/private/tmp/gsh-ptc-')
 const {Context}=await load('cordis')
 const ctx=new Context();let release,browser
 try{
 const {LocalFileSystem}=await load('dsh-fs-local')
 const {LocalSubprocessRuntime}=await load('dsh-subprocess-local')
 const {LocalSandboxProvider}=await load('dsh-sandbox-local')
 const {NodePtcRuntime}=await load('dsh-ptc-runtime-node')
 const {PtcToolRegistry}=await load('dsh-tool-registry-ptc')
 const {defineTool,ToolsService}=await load('dsh-tools')
 new LocalFileSystem(ctx,LocalFileSystem.Config({}))
 const {LocalAttachmentStore}=await load('dsh-attachment-local')
 new LocalAttachmentStore(ctx,{dshHome:home})
 new LocalSubprocessRuntime(ctx)
 new LocalSandboxProvider(ctx,LocalSandboxProvider.Config({}))
 ctx.reflect.provide('sandboxPolicy',{defaultMode:'read-only',resolve:()=>({workspaceRoot:home,mode:'read-only',sessionId:'fixture'})})
 ctx.reflect.provide('workingDirectory',{ensure:async()=>home,get:()=>home})
 const bootstrapPath=path.join(home,'process.mjs')
 fs.copyFileSync(path.join(root,'dsh-ptc-runtime-node/lib/process.js'),bootstrapPath)
 const runtime=new NodePtcRuntime(ctx,{...NodePtcRuntime.Config({executionMode:'persistent-in-memory'}),launch:{kind:'node-script',executable:'/opt/homebrew/bin/node',bootstrapPath}})
 let registry
 ctx.reflect.provide('systemPrompt',{tools(){}})
 new ToolsService(ctx)
 registry=new PtcToolRegistry(ctx,{name:'run_code',runtime})
 ctx.tools.setRoot(registry)
 const {register}=await import(pathToFileURL(path.resolve(process.argv[2]||'.','plugin.mjs')))
 ctx.reflect.provide('llm',{resolveModelInfo:async()=>({inputModalities:['image']})})
 const inputs=[]
 const page={id:'fixture',elements:async()=>[{role:'button',name:'Next',ref:'@1'}],act:async step=>{inputs.push(step);return {dispatched:true}}}
 const real=process.argv.includes('--chrome')
 const openBrowser=async()=>{
   if(!real)return {page,async open(){},async close(){}}
   const {launchBrowser}=await import(pathToFileURL(path.resolve(process.argv[2]||'.','virtual.mjs')))
   browser=await launchBrowser()
   const open=browser.open
   browser.open=async()=>{
     const p=await open()
     await p.call('Runtime.evaluate',{expression:"document.body.innerHTML='<button onclick=\"document.title=String(++window.count)\">Next</button>';window.count=0"})
     return p
   }
   return browser
 }
 register(ctx,{defineTool},'fixture',openBrowser)
 const events=[]
 const agent={ctx,session:{id:'fixture',header:{cwd:home},append:(name,payload)=>events.push(name)},options:{provider:'mock',model:'mock'}}
 release=()=>runtime.release(agent)
 const entry=registry.get('run_code')
 const signal=AbortSignal.timeout(20000)
 let seq=0
 async function run(code){
  const callId='fixture'+(++seq)
  const result=await entry.execute({code,description:"GSH fixture"},{signal,agent,callId,rootCallId:callId,token:{},deferContext(){},concludeTurn(){}})
  console.log('run_code',JSON.stringify(result).slice(0,460))
  return result
 }
 await run('const state=JSON.parse(await tools.vision({action:"virtual"})); const key:string="next"; inspect(state.connected); inspect(await tools.gsh({op:"save",name:key,steps:[{op:"press",role:"button",name:"Next"}]}))')
 await run('const nodes=await tools.gsh({op:"elements"}); if(nodes.items.some(x=>x.name==="Next"))for(let i=0;i<3;i++)inspect(await tools.gsh({op:"run",name:key})); inspect(await tools.gsh({op:"list"}))')
 if(real){
   assert.equal((await browser.list())[0].title,'3')
   const frame=await run('const shot=await tools.gsh({op:"frame"}); inspect([shot.image.width,shot.image.height]); inspect(shot.image)')
   assert.match(JSON.stringify(frame),/1024/)
 }
 else {assert.equal(inputs.length,3);assert.ok(inputs.every(s=>s.ref==='@1'))}
 await run('inspect(JSON.parse(await tools.vision({action:"disconnect"})).released)')
 assert.ok(events.includes('tool/ptc-dispatch'))
 console.log('PASS real run_code, persistent TS variable, nested GSH bindings, 3 presses',real?'Chrome':'fixture',events.length)
 }finally{if(browser&&!browser.closed)await browser.close();await release?.();await ctx.dispose?.();fs.rmSync(home,{recursive:true,force:true})}
}
main().catch(e=>{console.error(e.stack?.slice(0,900),e.cause?.message);process.exitCode=1})
