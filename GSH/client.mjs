import {randomUUID} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {catalog,matchWindows,sourceFor,launchNative} from '../DSH/visual-context/discovery.mjs'
import {bindTail,rpc} from '../DSH/visual-context/tail.mjs'
import {Program} from '../DSH/visual-context/program.mjs'
import {Journal,observe} from './context.mjs'
import {screenSteps} from './screen.mjs'

const local={provider:'local',model:'GSH',sessionId:'local'}
async function open(source,signal){
  const token=randomUUID()
  const child=await launchNative(token,signal,source)
  try{
    const tmp=execFileSync('/usr/bin/getconf',['DARWIN_USER_TEMP_DIR'],{encoding:'utf8'}).trim()
    const path=join(tmp,'gsh-studio','shell-'+child.pid+'.sock')
    const {active,features,session,desktop}=await rpc(path,{op:'status'},signal)
    if(!active||!session||desktop||!features?.includes('pair.v1'))throw Error('source_mismatch')
    const read=(q,s)=>rpc(path,{...q,session},s)
    const pair=await read({op:'visual-pair',token,label:'GSH local tools'},signal)
    if(!pair.granted||!pair.client||pair.window!==source.window)throw Error('pair_mismatch')
    const client=pair.client
    const control=await read({op:'request',client,scope:'background'},signal)
    const binding=bindTail({...local,agentSession:local.sessionId,path,session,
      store:{saveImage:async({data})=>data},limit:null,maxHz:60})
    return {child,source,read,client,control:control.granted,binding,journal:new Journal(),abort:new AbortController()}
  }catch(e){child.stdin.end();throw e}
}

async function image(c,signal){
  c.binding.refresh()
  const frame=await c.binding.sample({...local,signal})
  if(!frame)throw Error('image_unavailable')
  frame.begin()
  frame.commit()
  c.needsView=false
  const {imageID,size,pixels,imageSize,attachment:png}=frame
  return {imageID,size,pixels,imageSize,png}
}

async function dispatch(c,step,signal,captureEpoch){
  signal.throwIfAborted()
  const actionID=randomUUID()
  const stop=()=>void c.read({op:'flow-stop',client:c.client,action_id:actionID}).catch(()=>{})
  if(step.op==='flow')signal.addEventListener('abort',stop,{once:true})
  try{
    const {result,via,stale}=await c.read({...step,action_id:actionID,client:c.client,captureEpoch},signal)
    if(!['dispatched','verified'].includes(result))throw Error(result??'unknown')
    return {ok:true,result,via,stale,actionID}
  }catch(e){
    throw Object.assign(e,{partial:{actionID,error:e.message}})
  }finally{signal.removeEventListener('abort',stop)}
}

export async function perform(c,tool,args,signal){
  const frame=c.binding.raw()
  if(args.imageID&&(c.needsView||args.imageID!==frame?.imageID))throw Error('stale_image')
  if(tool==='screen'){
    const steps=screenSteps(args,c.needsView?null:frame)
    if(!steps.length)return {ok:true}
    c.needsView=true
    if(args.imageID){
      const first=steps[0]
      if(first.imageID)first.strict=true
      else{
        // Motion cannot take imageID. Validate before down, without locking
        // the frame during the drag (which itself causes a repaint).
        const status=await c.read({op:'status'},signal)
        if(!status.active||!frame.version||status.vision?.version!==frame.version||
           !Number.isInteger(frame.captureEpoch)||status.captureEpoch!==frame.captureEpoch)throw Error('stale_image')
      }
    }
    let done=0,last
    try{
      for(const step of steps){
        last=await dispatch(c,step,signal,frame.captureEpoch)
        done++
      }
      return {...last,done}
    }catch(e){return {ok:false,done,error:e.message,partial:e.partial}}
  }
  c.needsView=true
  const {op,ref,name,contains,role,text,ms}=args
  if(ref){
    try{return await dispatch(c,{op,ref,text},signal)}
    catch(e){return {ok:false,error:e.message,partial:e.partial}}
  }
  const act=(op,item,text,s)=>{
    if(!item.ref)throw Error(item.enabled===false?'element_disabled':'element_not_actionable')
    return dispatch(c,{op,ref:item.ref,text},s)
  }
  const io={
    async elements(s){
      const scan=await c.read({op:'ax'},s)
      if(!scan.complete)throw Error('incomplete_ax')
      return scan.items
    },
    press:(item,s)=>act('press',item,undefined,s),
    set:(item,text,s)=>act('set',item,text,s)
  }
  const steps=args.steps??[{op,name,contains,role,text,ms}]
  return new Program().execute({op:'run',steps},io,signal)
}

async function feedback(c,args,result,signal){
  const mode=args.feedback??(args.action==='context'?'context':args.action==='elements'?'controls':'image')
  if(mode==='context'){
    const {scan,outcome}=await observe(c.read,args,signal,result.ok===false)
    result.context=c.journal.record(scan,args,outcome,result.observations)
    if(result.context.observationsStored)delete result.observations
  }
  if(mode==='controls'||mode==='both'){
    try{
      const {items,complete}=await c.read({op:'ax'},signal)
      const {role,contains,limit=100}=args.filter??{}
      const hits=items.filter(i=>(!role||i.role===role)&&(!contains||i.name?.includes(contains)))
      Object.assign(result,{items:hits.slice(0,limit),complete,omitted:hits.length-Math.min(limit,hits.length)})
    }catch(e){if(mode!=='both')throw e;result.controlsError=e.message}
  }
  if(mode==='both'||mode==='image')Object.assign(result,await image(c,signal))
  return result
}

export class GSH {
  #current
  #busy=false
  #timer
  close(){
    clearTimeout(this.#timer)
    const c=this.#current
    this.#current=undefined
    if(c){
      c.abort.abort()
      c.binding.close()
      c.child.stdin.end()
    }
  }
  async call(tool,args,signal){
    if(this.#busy)throw Error('busy')
    this.#busy=true
    clearTimeout(this.#timer)
    try{
      const c=this.#current
      const action=tool==='vision'?args.action:tool
      if(action==='disconnect'){this.close();return {connected:false}}
      if(action==='status'){
        if(!c)return {connected:false}
        const {controls,suspended}=await c.read({op:'status'},signal)
        return {connected:true,source:c.source.label,control:controls,suspended}
      }
      if(action==='windows'||action==='connect'){
        if(process.platform!=='darwin')throw Error('macos_required')
        const data=await catalog(signal,args.window)
        if(action==='windows')return {windows:matchWindows(data.windows,args)}
        const source=sourceFor(data,args)
        if(source.error)return source
        const next=await open(source,signal)
        try{
          const result=await feedback(next,args,{connected:true,source:source.label,control:next.control},signal)
          signal.throwIfAborted()
          if(next.child.exitCode!==null||next.child.signalCode)throw Error('source_unavailable')
          this.close()
          this.#current=next
          next.child.once('exit',()=>{if(this.#current===next)this.close()})
          return result
        }catch(e){next.binding.close();next.child.stdin.end();throw e}
      }
      if(!c)throw Error(action==='recall'||args.since?'snapshot_expired':'connect_first')
      signal=AbortSignal.any([signal,c.abort.signal])
      if(args.since)c.journal.get(args.since)
      if(action==='recall')return c.journal.recall(args)
      if(action==='receipt')return await c.read({op:'receipt',action_id:args.actionID},signal)
      if(action==='view'){
        if(args.level)c.binding.level(args.level)
        if(args.rect||args.full)c.binding.crop(args.rect??null)
      }
      if(tool==='vision')return await feedback(c,args,{},signal)
      const result=await perform(c,tool,args,signal)
      // A failed observation never changes a dispatch into a retry.
      try{return await feedback(c,args,result,signal)}
      catch(e){return {...result,feedbackError:e.message}}
    }finally{
      this.#busy=false
      if(this.#current)this.#timer=setTimeout(()=>this.close(),900000).unref()
    }
  }
}
