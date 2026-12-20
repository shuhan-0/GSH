// Optional host-side API. Only the host holds the transport and control binding.
import {setTimeout as sleep} from 'node:timers/promises'
import {compile,runHand} from './hand.mjs'
import {rpc} from './tail.mjs'

const fail=reason=>{throw Error(reason)}
const positive=n=>Number.isSafeInteger(n)&&n>0

// Acquire all conflicting resources together, in submission order. A cancelled
// waiter never holds a lock. A running call retains its locks until it settles.
export function createBus(){
  const queue=[],held=new Set(),stop=new AbortController()
  function pump(){
    const reserved=new Set(held)
    for(const job of [...queue]){
      const blocked=job.keys.some(k=>reserved.has(k))
      for(const k of job.keys)reserved.add(k)
      if(blocked)continue
      queue.splice(queue.indexOf(job),1)
      job.signal.removeEventListener('abort',job.remove)
      for(const k of job.keys)held.add(k)
      job.start(()=>{
        for(const k of job.keys)held.delete(k)
        pump()
      })
    }
  }
  function acquire(keys,signal){
    signal.throwIfAborted()
    return new Promise((start,reject)=>{
      const job={keys,signal,start,remove(){
        queue.splice(queue.indexOf(job),1)
        reject(signal.reason)
        pump()
      }}
      queue.push(job)
      signal.addEventListener('abort',job.remove,{once:true})
      pump()
    })
  }
  function behavior({pid,window,channel,send},parent){
    if(!positive(pid)||!positive(window)||typeof channel!=='string'||!channel||typeof send!=='function')fail('invalid_target')
    const keys=['pid:'+pid,'window:'+window,'channel:'+channel]
    const cancel=new AbortController()
    const signal=AbortSignal.any([cancel.signal,stop.signal,parent].filter(Boolean))
    signal.throwIfAborted()
    let version=0,pending=[],active=null,running=false
    signal.addEventListener('abort',()=>{pending=[];version++},{once:true})
    const snapshot=()=>({version,running,closed:signal.aborted,active,pending:pending.slice()})
    function submit({base,author,groups,mode='replace'}){
      signal.throwIfAborted()
      if(base!==version)fail('stale_plan')
      if(!['append','replace'].includes(mode)||typeof author!=='string'||!author.trim()||!Array.isArray(groups))fail('invalid_plan')
      const entries=groups.map(commands=>{
        const steps=compile(commands)
        if(steps.some(s=>s.op==='zoom'||s.op==='full'))fail('window_coordinates_only')
        const delay=steps.length===1&&steps[0].op==='wait'?steps[0].ms:null
        return Object.freeze({author,commands,delay})
      })
      pending=mode==='append'?pending.concat(entries):entries
      return ++version
    }
    async function run(){
      if(running)fail('already_running')
      signal.throwIfAborted()
      running=true
      let done=0
      try{
        while(pending.length){
          const first=pending[0]
          const release=first.delay===null?await acquire(keys,signal):null
          try{
            signal.throwIfAborted()
            // A planner may have replaced the entire tail while we queued.
            if(first!==pending[0])continue
            active=pending.shift()
            version++
            if(first.delay!==null)await sleep(first.delay,undefined,{signal})
            else {
              const result=await send(first.commands,signal)
              if(result?.ok!==true)return failure(signal.aborted?'cancelled':result?.error??'unknown',result)
            }
            done++
            active=null
          }finally{release?.()}
        }
        return signal.aborted?failure('cancelled'):{ok:true,done}
      }catch(e){return failure(signal.aborted?'cancelled':e.message)}
      finally{running=false;active=null}
      function failure(error,partial){
        cancel.abort()
        return {ok:false,done,error,author:active?.author,partial}
      }
    }
    return {snapshot,submit,run,cancel:()=>cancel.abort()}
  }
  return {behavior,close:()=>stop.abort()}
}

// Native window-local 0..1000 coordinates, even for a shared display.
// Never invoke control, activate an app or mutate the session's pinned window.
export async function backgroundWindow({path,session,client,pid,window},signal,call=rpc){
  if(!path||!session||!client||!positive(pid)||!positive(window))fail('invalid_target')
  const request=(q,s)=>call(path,{...q,session,client},s)
  const status=await request({op:'status'},signal)
  if(status.session!==session)fail('session_changed')
  if(!status.features?.includes('background-window.v1'))fail('background_window_unsupported')
  return Object.freeze({channel:path,pid,window,send(commands,active){
    return runHand({binding:{view:()=>null}},commands,active,async q=>{
      if(q.op==='hand-status'){
        const state=await request(q,active)
        if(!state.granted||state.scope!=='background')fail('background_control_required')
        return {granted:true,desktop:false}
      }
      const body={...q,window,backgroundPID:pid}
      // After dispatch, drain the receipt before yielding the window to a peer.
      active.throwIfAborted()
      if(q.op!=='flow')return request(body)
      const stop=()=>void request({op:'flow-stop',action_id:q.action_id}).catch(()=>{})
      active.addEventListener('abort',stop,{once:true})
      try{return await request(body)}
      finally{active.removeEventListener('abort',stop)}
    })
  }})
}
