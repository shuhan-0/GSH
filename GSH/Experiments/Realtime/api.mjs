// A local OpenAI-compatible endpoint. Only the Windows host sees window IDs,
// action references and keyboard/mouse APIs. No tool auto-dispatch in the server.
import {spawn} from 'node:child_process'
import {randomUUID} from 'node:crypto'
import {once} from 'node:events'
import {access} from 'node:fs/promises'
import {createServer} from 'node:net'
import {fileURLToPath} from 'node:url'
import {setTimeout as sleep} from 'node:timers/promises'

const build=name=>fileURLToPath(new URL('../../../build/'+name,import.meta.url))
export const profiles={
  owl:['GUI-Owl-1.5-2B-Instruct-GGUF','GUI-Owl-1.5-2B-Instruct.Q5_K_M.gguf','GUI-Owl-1.5-2B-Instruct.mmproj-Q8_0.gguf'],
  gemma:['gemma-4-E2B-it-qat-q4_0-gguf','gemma-4-E2B_q4_0-it.gguf','gemma-4-E2B-it-mmproj.gguf'],
  qwen2:['Qwen3.5-2B-GGUF','Qwen3.5-2B-Q5_K_M.gguf','mmproj-F16.gguf'],
  qwen4:['Qwen3.5-4B-GGUF','Qwen3.5-4B-Q4_K_M.gguf','mmproj-F16.gguf'],
  ministral:['Ministral-3-3B-Instruct-2512-GGUF','Ministral-3-3B-Instruct-2512-Q4_K_M.gguf','mmproj-F16.gguf']
}
const host='127.0.0.1'
async function availablePort(){
  const s=createServer()
  s.listen(0,host)
  await once(s,'listening')
  const {port}=s.address()
  await new Promise(resolve=>s.close(resolve))
  return port
}
export async function apiWorker(profile,signal,{fast=false}={}){
  const external=profile==='vllm'
  const limit=Number(process.env.GSH_CONTEXT??6144)
  if(!Number.isInteger(limit)||limit<2048)throw Error('invalid GSH_CONTEXT')
  const imageTokens=Number(process.env.GSH_IMAGE_TOKENS??(fast?96:280))
  if(!external&&(!Number.isSafeInteger(imageTokens)||imageTokens<1||imageTokens>limit))throw Error('invalid GSH_IMAGE_TOKENS')
  let model,base,key,proc,exited,serverError,tail=''
  const close=async()=>{
    if(!proc)return
    if(proc.exitCode===null&&!proc.killed)proc.kill()
    await exited
  }
  if(external){
    base=(process.env.GSH_VLLM_URL||'http://127.0.0.1:8000/v1').replace(/\/$/,'')
    if(!/^http:\/\/(127\.0\.0\.1|localhost):\d+\/v1$/.test(base))throw Error('expected local vLLM /v1 URL')
    key=process.env.GSH_API_KEY
    model=process.env.GSH_API_MODEL
  }else{
    if(!Object.hasOwn(profiles,profile))throw Error('unknown model '+profile)
    const [dir,weights,vision]=profiles[profile]
    const files=[weights,vision].map(name=>build('models/'+dir+'/'+name))
    const exe=process.env.GSH_LLAMA_SERVER||build('llama-b13368/llama-server.exe')
    await Promise.all([exe,...files].map(path=>access(path)))
    const port=await availablePort()
    base='http://'+host+':'+port+'/v1'
    model=profile
    key=randomUUID()
    const args=['--host',host,'--port',String(port),'--no-webui','--no-slots','--offline',
      '--model',files[0],'--mmproj',files[1],'--alias',model,'--parallel','1','--threads','3',
      '--device',process.env.GSH_DEVICE||'Vulkan0','--gpu-layers',process.env.GSH_GPU_LAYERS||'all',
      '--ctx-size',String(limit),'--batch-size','512','--ubatch-size','256','--image-max-tokens',String(imageTokens),
      '--no-context-shift','--cache-ram','0','--cache-prompt','--reasoning','off','--jinja']
    if(process.env.GSH_VISION_CPU==='1')args.push('--no-mmproj-offload')
    proc=spawn(exe,args,{windowsHide:true,stdio:['ignore','ignore','pipe'],env:{...process.env,LLAMA_API_KEY:key}})
    proc.stderr.on('data',chunk=>{
      tail=(tail+chunk).slice(-1600)
      if(process.env.GSH_SERVER_LOG==='1')process.stderr.write(chunk)
    })
    exited=once(proc,'exit').catch(e=>{serverError=e})
  }
  const headers={'Content-Type':'application/json',...(key?{Authorization:'Bearer '+key}:{})}
  const send=(route,payload,ms=90000)=>fetch(base+route,{headers,redirect:'error',
    signal:AbortSignal.any([signal,AbortSignal.timeout(ms)]),
    ...(payload?{method:'POST',body:JSON.stringify(payload)}:{})})
  try{
    const until=performance.now()+90000
    for(;;){
      signal.throwIfAborted()
      if(serverError)throw serverError
      if(proc&&proc.exitCode!==null)throw Error('local server stopped '+tail)
      const res=await send('/models',null,3000).catch(()=>null)
      if(res?.ok){
        const names=(await res.json()).data.map(m=>m.id)
        model??=names[0]
        if(!names.includes(model))throw Error('unknown API model '+model)
        break
      }
      if(external||performance.now()>until)throw Error('local API unavailable '+(res?.status??'')+' '+tail)
      await sleep(125,undefined,{signal})
    }
  }catch(e){await close();throw e}
  let request,messages,used,ready=true
  function reset(){
    request=randomUUID().slice(0,12)
    messages=[]
    used=0
  }
  reset()
  async function read(line){
    if(ready){
      ready=false
      return {ready:true,model,backend:external?'vLLM API':'Windows llama.cpp Vulkan',limit,
        ...(!external?{serverPid:proc.pid,imageTokens,fast}:{})}
    }
    const msg=JSON.parse(line)
    if(msg.reset){reset();return {reset:true}}
    const started=performance.now()
    const codes=msg.choices||''
    if(codes&&!/^[A-Z]+$/.test(codes))throw Error('invalid action alphabet')
    const max_tokens=msg.grammar?msg.budget:codes?1:msg.field?40:80
    const turn={role:'user',content:[...(msg.png?[{type:'image_url',image_url:{url:'data:image/png;base64,'+msg.png}}]:[]),
      {type:'text',text:msg.task}]}
    let rotated=false
    for(;;){
      if(!messages.length)messages.push({role:'system',content:msg.system})
      const body={model,messages:[...messages,turn],temperature:0,max_tokens,stream:false,
        chat_template_kwargs:{enable_thinking:false},
        ...(!external?{cache_prompt:used>0,id_slot:0}:{}),
        ...(msg.grammar?{grammar:msg.grammar}:{}),
        ...(codes?(external?{structured_outputs:{choice:[...codes]}}:{grammar:'root ::= ['+codes+']'}):{})}
      const response=await send('/chat/completions',body)
      const data=await response.json()
      if(!response.ok){
        const reason=String(data.error?.message??data.message??response.status)
        if(used&&!rotated&&/exceed.*context|context.*(exceed|full|size|length)|too many tokens/i.test(reason)){
          reset()
          if(msg.grammar)return {full:true}
          rotated=true;continue
        }
        throw Error(reason.slice(0,350))
      }
      const choice=data.choices[0],answer=choice.message.content??''
      if(codes&&(answer.length!==1||!codes.includes(answer)))throw Error('invalid action token '+JSON.stringify(answer.slice(0,16)))
      messages.push(turn,{role:'assistant',content:answer})
      const {prompt_tokens:prompt,completion_tokens:tokens}=data.usage
      const cached=data.timings?.cache_n??data.usage.prompt_tokens_details?.cached_tokens
      used=prompt+tokens
      return {request,answer,complete:!!codes||choice.finish_reason==='stop',inputTokens:prompt-(cached??0),
        outputTokens:tokens,reused:cached,context:used,image:!!msg.png,rotated:rotated||undefined,
        ms:Math.round(performance.now()-started)}
    }
  }
  return {read,close}
}
