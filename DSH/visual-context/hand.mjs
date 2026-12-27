import {randomUUID} from 'node:crypto'
import {setTimeout as sleep} from 'node:timers/promises'

const full=[0,0,1,1]
const number=/^-?(?:\d+(?:\.\d+)?|\.\d+)$/
const fail=reason=>{throw Error(reason)}
function parse(line,view){
  // Accept coordinates written as x,y or x, y. Type and key arguments
  // are literal and must never be split at a comma.
  const [op,...tokens]=line.split(/^(?:click|move|scroll|drag|zoom)\s/.test(line)?/\s*,\s*|\s+/:/\s+/)
  if(op==='type'){
    const raw=line.slice(4).trimStart()
    let text=raw
    if(raw.startsWith('"')){
      try{text=JSON.parse(raw)}catch{fail('invalid_quoted_text')}
    }
    if(!text)fail('text_required')
    return {op,text}
  }
  if(op==='key'){
    if(tokens.length!==1)fail('key_required')
    return {op,key:tokens[0].toLowerCase()}
  }
  const via=op==='click'&&['mouse','ax'].includes(tokens.at(-1))?tokens.pop():undefined
  const args=tokens.map(t=>number.test(t)?Number(t):NaN)
  if(!args.every(Number.isFinite))fail('invalid_number')
  if(op==='wait'&&args.length===1&&args[0]>=0)return {op,ms:args[0]}
  if(op==='full'&&!args.length)return {op}
  const [l,t,w,h]=view
  function point(x,y){
    if(!(x>=0&&x<=1000&&y>=0&&y<=1000))fail('point_outside_view')
    return {x:l+w*Math.min(.999999,x/1000),y:t+h*Math.min(.999999,y/1000)}
  }
  if(op==='zoom'&&args.length===4){
    const [x,y,r,b]=args
    if(!(x>=0&&y>=0&&r<=1000&&b<=1000&&x<r&&y<b))fail('invalid_zoom')
    return {op,rect:[l+w*x/1000,t+h*y/1000,w*(r-x)/1000,h*(b-y)/1000]}
  }
  if((op==='move'||op==='click')&&args.length===2)return {op,...point(...args),...(via?{via}:{})}
  if(op==='scroll'&&[1,3].includes(args.length)){
    const delta=args.pop()
    if(!Number.isInteger(delta)||!delta||Math.abs(delta)>2147483647)fail('invalid_scroll')
    return {op,delta,...point(...(args.length?args:[500,500]))}
  }
  if(op==='drag'&&[4,5].includes(args.length)){
    const [x,y,r,b,durationMs=420]=args,to=point(r,b)
    if(durationMs<=0)fail('invalid_duration')
    return {op,...point(x,y),toX:to.x,toY:to.y,durationMs}
  }
  fail('invalid_command')
}

export function compile(commands,view=full){
  if(typeof commands!=='string'||!commands.trim())fail('commands_required')
  return commands.trim().split(/\r?\n/).map((s,i,lines)=>{
    try{
      const step=parse(s.trim(),view??full)
      if(['zoom','full'].includes(step.op)&&i!==lines.length-1)fail('view_change_must_be_last')
      return step
    }catch(e){throw Object.assign(e,{line:i+1})}
  })
}

async function dragFlow(step,state,call){
  const {x,y,toX,toY,durationMs}=step
  let a={x,y},b={x:toX,y:toY},window
  if(state.desktop){
    const {display:[left,top,width,height],windows}=await call({op:'windows'})
    const global=p=>({x:left+p.x*width,y:top+p.y*height})
    const local=(p,[l,t,w,h])=>({x:(p.x-l)/w,y:(p.y-t)/h})
    const inside=p=>p.x>=0&&p.y>=0&&p.x<1&&p.y<1
    const target=windows.find(w=>(state.autoTarget||w.window===state.window)&&inside(local(global(a),w.bounds)))
    if(!target)fail('drag_target_missing')
    window=target.window
    a=local(global(a),target.bounds)
    b=local(global(b),target.bounds)
    if(!inside(b))fail('drag_outside_window')
  }
  return {op:'flow',window,steps:[{op:'down',...a},{op:'move',...b,ms:durationMs},{op:'up'}]}
}

// Post-action coordinates use the full source even if the action is on a detail.
function planView(after,steps,current){
  if(after===undefined)return
  if(steps.some(s=>s.op==='zoom'||s.op==='full'))fail('conflicting_view')
  if(after==='same')return current
  if(after==='full')return null
  if(typeof after!=='string'||!/^zoom[ \t]/.test(after)||/[\r\n]/.test(after))fail('invalid_after')
  return parse(after,full).rect
}

export async function runHand(c,commands,signal,call,after){
  let line=0,done=0,actionID,subscription,via,observation
  try{
    const page=c.browser?.page
    const view=c.binding.view()
    const steps=compile(commands,view)
    const rect=planView(after,steps,view)
    if(page&&steps.some(s=>s.via))fail('native_click_only')
    const lastAction=steps.findLast(s=>!['wait','zoom','full'].includes(s.op))
    let state=c.exercise?{granted:true}:null
    for(const step of steps){
      line++
      actionID=undefined
      signal.throwIfAborted()
      if(page!==c.browser?.page)fail('page_changed')
      const {op}=step
      if(op==='wait'){
        for(let left=step.ms;left>0;left-=2147483647)await sleep(Math.min(2147483647,left),undefined,{signal})
      }
      else if(op==='zoom'||op==='full')c.binding.crop(step.rect??null)
      else if(page){
        const r=await page.act(step,signal)
        actionID=r.actionID
        c.trace.add('action',{...r,source:step.x!=null?[step.x,step.y]:undefined})
        if(r.stopped)fail(r.stopped)
      }else{
        state??=await call({op:'hand-status'})
        if(!state.granted)fail('control_required')
        const body=op==='drag'?await dragFlow(step,state,call):{...step,...(state.desktop&&step.x!=null?{desktop:true}:{})}
        signal.throwIfAborted()
        if(after!==undefined&&step===lastAction){
          try{
            const sub=await call({op:'subscribe',policy:'events',ttl:5,...(rect?{rect}:{})})
            subscription=sub.subscription
          }catch{signal.throwIfAborted();observation="unavailable"}
        }
        signal.throwIfAborted()
        actionID=randomUUID()
        const r=await call({...body,action_id:actionID})
        if(op==='click')via=r.via
        if(r.result!=='dispatched'&&r.result!=='verified')fail(r.result??'unknown')
      }
      done++
    }
    if(after!==undefined){
      if(subscription){
        try{
          const event=await call({op:'next',subscription,since:0,waitMs:180})
          observation=Number.isSafeInteger(event.cursor)&&event.cursor>=0
            ?(event.cursor>0?'pixels_changed':'pixels_unchanged'):'unavailable'
        }catch{observation='unavailable'}
      }
      if(!signal.aborted&&page===c.browser?.page){
        if(after!=='same')c.binding.crop(rect)
        c.binding.refresh()
      }
    }
    return {ok:true,...(lastAction&&!page?{result:'dispatched'}:{}),...(via?{clickVia:via}:{}),...(after!==undefined?{after,observation}:{})}
  }catch(e){
    return {ok:false,error:e.message,line:e.line??(line||1),done,actionID,
      next:e.message==='control_required'?'vision control':undefined}
  }finally{
    if(subscription)await call({op:'unsubscribe',subscription}).catch(()=>{})
  }
}
