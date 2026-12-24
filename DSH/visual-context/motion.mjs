import {performance} from 'node:perf_hooks'
import {setTimeout as sleep} from 'node:timers/promises'
import {randomUUID} from 'node:crypto'

const clock=()=>performance.now()
const elapsed=t=>Math.round((clock()-t)*10)/10
export async function drag(page,a,signal){
  const started=clock(),duration=a.durationMs??420,hz=a.hz??60
  if(!Number.isFinite(duration)||duration<=0||!Number.isFinite(hz)||hz<=0||hz>120)throw Error("invalid_motion")
  if(page.dragging)throw Error("pointer_busy")
  page.dragging=true
  let held=false,release='not_pressed',last,startedMove,stopped,finish
  const actionID=randomUUID(),path=[]
  const send=(type,pt,buttons)=>page.call("Input.dispatchMouseEvent",{...pt,type,buttons,button:type==="mouseMoved"&&!buttons?"none":"left",clickCount:type==="mouseMoved"?0:1})
  try{
    signal?.throwIfAborted()
    const view=await page.viewport()
    const from=await page.point(a,false)
    let to=await page.point({x:a.toX,y:a.toY,ref:a.toRef},false)
    const norm=p=>[+(p.x/view.width).toFixed(5),+(p.y/view.height).toFixed(5)]
    last=from
    await send('mouseMoved',from,0)
    signal?.throwIfAborted()
    held=true
    await send('mousePressed',from,1)
    startedMove=clock()
    path.push([0,...norm(from)])
    for(;;){
      signal?.throwIfAborted()
      const next=Math.min(duration,(Math.floor((clock()-startedMove)*hz/1000)+1)*1000/hz)
      await sleep(Math.max(0,next-(clock()-startedMove)),undefined,{signal})
      if(a.track&&a.toRef)to=await page.point({ref:a.toRef},false)
      const u=Math.min(1,Math.max(next,clock()-startedMove)/duration)
      const k=u*u*(3-2*u)
      const pt={x:from.x+(to.x-from.x)*k,y:from.y+(to.y-from.y)*k}
      signal?.throwIfAborted()
      await send('mouseMoved',pt,1)
      last=pt
      if(path.length<512||u===1)path.push([elapsed(startedMove),...norm(pt)])
      if(u===1)break
    }
  }catch(e){
    if(!held)throw e
    stopped=signal?.aborted?'cancelled':'motion_failed'
  }finally{
    if(held){
      try{await send('mouseReleased',last,0);release='sent'}
      catch{release='unknown';stopped='release_unknown'}
      page.seq++
    }
    page.dragging=false
    finish=clock()
  }
  return {actionID,page:page.id,op:'drag',path,release,stopped,dispatched:!stopped,
    timing:{prepareMs:Math.round((startedMove??finish)-started),dispatchMs:Math.round(finish-(startedMove??finish))}}
}
