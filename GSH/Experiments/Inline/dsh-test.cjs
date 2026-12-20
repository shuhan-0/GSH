// Local DSH LLM runtime, synthetic upstream. No production plugin registration.
const {pathToFileURL}=require('node:url')
const assert=require('node:assert/strict')
const root='/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai/'
async function run(){
 const load=name=>import(pathToFileURL(root+name+'/lib/index.js').href)
 const {Context}=await load('cordis')
 const {LlmAdapter,LlmRuntime,markAgentLoopRequest,isAgentLoopRequest,createUserMessage}=await load('dsh-llm')
 const {observe}=await import('./stream.mjs')
 const ctx=new Context()
 new LlmRuntime(ctx)
 let starts=0,seen=0,emitted=0
 const tag='ab1209ce'
 const source=[
  {type:'reasoning-delta',index:0,text:'@'+tag+'+ C0,0\n'},
  {type:'block-end',index:0,block:{type:'reasoning',text:''}},
  {type:'text-delta',index:1,text:'测试\n@'+tag+'+ C50'},
  {type:'text-delta',index:1,text:'0,350\n'},
  {type:'text-delta',index:1,text:'继续。'},
  {type:'block-end',index:1,block:{type:'text',text:'测试\n@'+tag+'+ C500,350\n继续。'}},
  {type:'finish',reason:{kind:'stop'}}
 ]
 class Local extends LlmAdapter {
  async resolveModel(provider,id){return {provider,id,name:id,inputModalities:['text']}}
  async *stream(){starts++;for(const chunk of source){emitted++;yield chunk}}
 }
 ctx.llm.registerAdapter(['mock'],new Local())
 const sandbox=observe({tag})
 ctx.on('llm/stream',(req,next)=>{
   if(!isAgentLoopRequest(req)||req.sessionId!=='fixture')return next()
   return (async function*(){
    for await(const chunk of next()){
      sandbox.push(chunk)
      if(sandbox.log.length&&!seen)seen=emitted
      yield chunk
    }
   })()
 })
 const signal=new AbortController().signal
 const call=await ctx.llm.prepareCall({provider:'mock',model:'test'},signal)
 const messages=[createUserMessage({source:{kind:'fixture'},content:[{type:'text',text:'@'+tag+'+ C0,0\n'}]})]
 const out=await Array.fromAsync(call.stream(markAgentLoopRequest({...call.config,sessionId:'fixture',messages,signal})))
 assert.deepEqual(out,source)
 const result=await sandbox.end()
 assert.equal(result.log.length,1)
 assert.equal(result.log[0].status,'shadow')
 assert.equal(seen,4);assert.equal(starts,1)
 console.log('PASS installed DSH LLM hook, simulated adapter, first complete line at chunk 4/7, no stream rewrite, zero tools')
 await ctx.dispose?.()
}
run().catch(e=>{console.error(e);process.exitCode=1})
