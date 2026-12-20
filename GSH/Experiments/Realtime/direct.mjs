// Binary duplex transport. Only the new observation crosses the pipe.
import {spawn} from 'node:child_process'
import {once} from 'node:events'
import {createInterface} from 'node:readline'
import {fileURLToPath} from 'node:url'
import {profiles} from './api.mjs'

const build=name=>fileURLToPath(new URL('../../../build/'+name,import.meta.url))
const literal=s=>s.replaceAll('<|','＜|').replaceAll('|>','|＞')
const opening=system=>'<|im_start|>system\n'+literal(system)+'<|im_end|>\n<|im_start|>user\n'
const assistant='<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n'
const empty=Buffer.alloc(0)

export async function directWorker(model,signal,{fast,think=0,trace=false,adapter}){
  if(!['qwen2','qwen4'].includes(model))throw Error('direct mode uses the Qwen3.5 chat template (qwen2 or qwen4)')
  const [folder,weights,projector]=profiles[model]
  const limit=Number(process.env.GSH_CONTEXT??6144)
  const imageTokens=Number(process.env.GSH_IMAGE_TOKENS??(fast?96:280))
  if(!Number.isSafeInteger(think)||think<0||think>Math.min(limit-1024,65536))throw Error('invalid thinking budget')
  if(!Number.isSafeInteger(limit)||limit<2048||!Number.isSafeInteger(imageTokens)||imageTokens<1||imageTokens>limit)
    throw Error('invalid GSH_CONTEXT or GSH_IMAGE_TOKENS')
  const dir=process.env.GSH_LLAMA_DIR||build('llama-b13368')
  const proc=spawn(dir+'/gsh-decode.exe',[
    ...[weights,projector].map(f=>build('models/'+folder+'/'+f)),
    process.env.GSH_DEVICE||'Vulkan0',process.env.GSH_GPU_LAYERS||'all',
    String(limit),String(imageTokens),process.env.GSH_VISION_CPU||'0',...(adapter?[adapter]:[])
  ],{windowsHide:true,stdio:['pipe','pipe','pipe']})
  let error='',first=true,previous='',ready=false,anchor,needsRestore=false,windows=false,v3=false
  proc.stderr.on('data',chunk=>{
    if(process.env.GSH_SERVER_LOG==='1')process.stderr.write(chunk)
    const message=String(chunk).match(/direct: [^\r\n]+/)
    if(message)error=message[0]
  })
  const lines=createInterface({input:proc.stdout,crlfDelay:Infinity})[Symbol.asyncIterator]()
  const stop=()=>{if(proc.exitCode===null)proc.kill()}
  signal.addEventListener('abort',stop,{once:true})
  proc.stdin.on('error',e=>{error=e.message})
  const exit=once(proc,'exit').catch(e=>{error=e.message})
  async function next(){
    const record=await lines.next()
    if(record.done){
      await exit
      throw Error(error||'decoder exited '+proc.exitCode+' (run build-direct.ps1 or enable GSH_SERVER_LOG)')
    }
    return record.value
  }
  async function send(op,budget,pre,png,post,grammar=empty,frames=[],reason=0,action=0){
    const sizes=[op,budget,pre.length,png.length,post.length,grammar.length]
    if(op>=6)sizes.push(frames.length)
    if(v3)sizes.push(reason,action)
    const parts=[Buffer.from(sizes.join(' ')+'\n')]
    for(const frame of frames){
      const text=Buffer.from(frame.text)
      parts.push(Buffer.from(text.length+' '+frame.png.length+'\n'),text,frame.png)
    }
    const packet=Buffer.concat([...parts,pre,png,post,grammar])
    proc.stdin.write(packet)
    let line=await next()
    const meta={}
    if(line.startsWith('THINK ')){
      const [,tokens,closed,us]=line.split(' ')
      Object.assign(meta,{thoughtTokens:+tokens,thoughtClosed:closed==='1',thoughtMs:Math.round(+us/1000)})
      line=await next()
    }
    while(line.startsWith('HEAD ')){
      const [,slot,chosen,hex,...scores]=line.split(' ')
      const head={slot,chosen:+chosen,hidden:Buffer.from(hex,'hex'),scores:scores.map(s=>s.split(':').map(Number))}
      ;(meta.heads??=[]).push(head)
      line=await next()
    }
    return {line,bytes:packet.length,meta}
  }
  async function request(msg){
    signal.throwIfAborted()
    if(!ready){
      const header=await next()
      if(!/^READY \d+ plan-v[123]$/.test(header))throw Error('outdated decoder, run build-direct.ps1')
      v3=header.endsWith('plan-v3')
      windows=v3||header.endsWith('plan-v2')
      if(!v3&&(think||trace||adapter))throw Error('thinking and action training require build-direct.ps1')
      ready=true
      return {ready,backend:'Windows llama.dll + mtmd',model,serverPid:proc.pid,
        limit:Number(header.split(' ')[1]),imageTokens,fast,think,trace,adapter}
    }
    if(msg.reset){first=true;anchor=undefined;needsRestore=false;return {reset:true}}
    const start=performance.now()
    const restored=msg.anchor!==undefined
    const rolling=msg.trail!==undefined
    if(msg.bookmark&&(first||restored||rolling||msg.review||msg.png))throw Error('bookmark requires a live execution prefix')
    if(rolling&&!windows)throw Error('recent images require build-direct.ps1')
    if(rolling&&!restored&&!msg.review)throw Error('missing plan for recent images')
    if(needsRestore&&!restored&&!msg.review)throw Error('restore the plan after memory evaluation')
    let save,extraBytes=0
    if(restored){
      const prefix=opening(msg.system)+literal(msg.anchor)+'\n'
      if(prefix!==anchor){
        const response=await send(2,0,empty,empty,Buffer.from(prefix))
        anchor=undefined
        if(response.line.startsWith('FULL '))return {full:true}
        const record=response.line.match(/^SAVED (\d+) (\d+) (\d+)$/)
        if(!record)throw Error('unexpected plan snapshot reply')
        save={prefixTokens:+record[1],prefixMs:+record[2]/1000,saveMs:+record[3]/1000}
        extraBytes=response.bytes
        anchor=prefix
      }
    }
    // The matched stream control gets the same current observation and
    // template as step mode, but preserves earlier steps in the sequence.
    const retain=restored&&msg.retain&&!save&&!needsRestore
    const reason=msg.review||msg.bookmark?0:think
    const op=rolling?(msg.review?8:retain?7:6):msg.review?4:retain?5:restored?3:first?1:reason?5:0
    if(retain&&msg.trail?.length)throw Error('cannot replay into a retained context')
    let before=restored?(retain?'<|im_end|>\n<|im_start|>user\n':''):
      (first||msg.review)?opening(msg.system):(reason?'<|im_end|>\n<|im_start|>user\nObservation:\n':'Observation:\n')
    const frames=[]
    for(const {text,png,result} of msg.trail??[]){
      frames.push({text:before+literal(text)+'\n',png})
      before='\n'+literal(result)+'\n'
    }
    const pre=Buffer.from(before+(restored?literal(msg.task)+'\n':''))
    const png=msg.png??empty
    const response=msg.bookmark?'Screen number: ':msg.review?(rolling?'Evidence: ':'Selection:\n'):'Action:\n'
    const suffix=reason?'<|im_end|>\n<|im_start|>assistant\n<think>\n':(op?assistant:'\n')+response
    const post=Buffer.from((restored?'\n'+literal(msg.cue??'Choose one command.'):
      '\n'+literal(msg.task))+suffix)
    const grammar=Buffer.from(previous===msg.grammar?'':msg.grammar)
    previous=msg.grammar
    const {line,bytes,meta}=await send(op,msg.budget,pre,png,post,grammar,frames,reason,msg.action?(trace?2:1):0)
    // A bookmark is the last continuation of the retiring sequence. Its
    // selection must never become a command or survive in the next step.
    needsRestore=!!(msg.review||msg.bookmark)
    if(line.startsWith('FULL '))return {full:true}
    const parts=line.match(/^(CMD|CUT) (\d+) (\d+) (\d+) (\d+) (\d+) (\d+) (\d+) (\d+) (.*)$/)
    if(!parts)throw Error('malformed decoder output')
    const [,kind,cached,input,output,total,pos,prefill,decode,restore,tail]=parts
    const hits=rolling?tail.match(/^(\d+) /):undefined
    if(rolling&&!hits)throw Error('missing image cache count')
    const answer=hits?tail.slice(hits[0].length):tail
    first=false
    return {answer,...meta,complete:kind==='CMD',inputTokens:+input-(meta.thoughtTokens??0),
      outputTokens:+output+(meta.thoughtTokens??0),context:+total,
      position:+pos,reused:+cached,reset:op!==0&&op!==5&&!retain,image:!!png.length,bytes:bytes+extraBytes,
      ...(op===3||op===6?{restoreMs:+restore/1000,...save}:{}),
      ...(rolling?{projectionHits:+hits[1],historyImages:frames.length}:{}),
      prefillMs:Math.round(+prefill/1000),ms:Math.round(+decode/1000),roundTripMs:Math.round(performance.now()-start)}
  }
  let busy=false
  async function read(msg){
    if(busy)throw Error('simultaneous use of the decoder')
    busy=true
    try{return await request(msg)}finally{busy=false}
  }
  async function close(){
    signal.removeEventListener('abort',stop)
    proc.stdin.end()
    const timer=setTimeout(stop,4000)
    try{await exit}finally{clearTimeout(timer)}
  }
  return {read,close,limit}
}
