// One listener per distinct region, scoped to a single in-flight adapter stream.
// The native helper completes "next" from Metal's region bitmask, not a screenshot loop.
async function nativeEvents(rpc,rect,minDelta,signal){
  let id,cursor=0
  async function subscribe(){
    const {subscription}=await rpc({op:'subscribe',policy:'events',rect,ttl:300,hz:12,minDelta})
    id=subscription
    cursor=0
  }
  await subscribe()
  return {
    async next(){
      const batch=await rpc({op:'next',subscription:id,since:cursor,waitMs:2500},signal)
      if(batch.remainingMs<4000){
        const previous=id
        await subscribe()
        await rpc({op:'unsubscribe',subscription:previous}).catch(()=>{})
        return true
      }
      const changed=batch.cursor>cursor
      cursor=batch.cursor
      return changed
    },
    close:()=>rpc({op:'unsubscribe',subscription:id}).catch(()=>{})
  }
}

// Headless Chrome has no native capture surface. Observe its DOM in an isolated world.
async function domEvents(page,signal){
  const {frameTree}=await page.call('Page.getFrameTree')
  const {executionContextId:contextId}=await page.call('Page.createIsolatedWorld',{frameId:frameTree.frame.id,worldName:'gsh-presets'})
  const evaluate=async expression=>{
    const r=await page.call('Runtime.evaluate',{contextId,expression,awaitPromise:true,returnByValue:true})
    if(r.exceptionDetails)throw Error('dom_listener_failed')
    return r.result.value
  }
  await evaluate(`(()=>{
    let pending=false,wake
    const observer=new MutationObserver(()=>{pending=true;wake?.()})
    observer.observe(document,{childList:true,subtree:true,characterData:true,attributes:true})
    globalThis.gshNext=()=>new Promise(resolve=>{
      const timer=setTimeout(()=>wake?.(),2500)
      wake=()=>{clearTimeout(timer);wake=null;resolve(pending);pending=false}
      if(pending)wake()
    })
    globalThis.gshStop=()=>{observer.disconnect();wake?.();delete globalThis.gshNext;delete globalThis.gshStop}
  })()`)
  const close=()=>evaluate('globalThis.gshStop?.()').catch(()=>{})
  const stop=()=>void close()
  signal.addEventListener('abort',stop,{once:true})
  return {next:()=>evaluate('globalThis.gshNext()'),close:()=>{signal.removeEventListener('abort',stop);return close()}}
}

export async function* listen(stream,program,io,{page,rpc,signal}){
  const groups=new Map()
  for(const p of program.presets.values()){
    if(!p.duringStream||p.paused)continue
    const key=JSON.stringify([p.region,p.minDelta])
    if(!groups.has(key))groups.set(key,{rect:p.region,minDelta:p.minDelta,rules:new Set()})
    groups.get(key).rules.add(p)
  }
  if(!groups.size){yield* stream;return}
  const cancel=new AbortController()
  const active=AbortSignal.any([signal,cancel.signal,program.cancel.signal])
  let serial=Promise.resolve()
  const tasks=[]
  const start=async group=>{
    const {rules,rect,minDelta}=group
    const failed=e=>{
      if(!active.aborted)for(const p of rules){p.paused=true;p.last=e.message}
    }
    try{
      active.throwIfAborted()
      const events=page?await domEvents(page,active):await nativeEvents(rpc,rect,minDelta,active)
      const task=async()=>{
        try{
          while(!active.aborted&&[...rules].some(p=>!p.paused)){
            if(!await events.next())continue
            serial=serial.then(async()=>{
              active.throwIfAborted()
              for(const p of rules)if(!p.paused)p.wakes++
              await program.checkpoint(io,active,rules)
            }).catch(failed)
            await serial
          }
        }catch(e){failed(e)}
        finally{await events.close()}
      }
      tasks.push(task())
    }catch(e){failed(e)}
  }
  const stop=async()=>{cancel.abort();await Promise.allSettled(tasks)}
  try{
    await Promise.all([...groups.values()].map(start))
    for await(const part of stream){
      if(part.type==='finish')await stop()
      yield part
    }
  }finally{await stop()}
}
