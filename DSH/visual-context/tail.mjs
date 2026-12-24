import {outsideCrop,splitVirtual,samePixels} from './views.mjs'
import {Sketch} from './sketch.mjs'
import net from 'node:net'
import {performance} from 'node:perf_hooks'

// One instance per explicit binding. No timer, auto-discovery, polling or model calls.
export function rpc(path, params, signal) {
  signal?.throwIfAborted()
  if(process.platform==='win32'&&path.startsWith('gsh:stdio:'))
    return import('./win32.mjs').then(({windowsRpc})=>windowsRpc(path,params,signal))
  return new Promise((resolve,reject)=>{
    const socket=net.createConnection({path,signal})
    const fail=e=>{socket.destroy();reject(e)}
    socket.on('error',fail)
    socket.setTimeout(params.op==="flow"?18000:5000,()=>fail(Error('timeout')))
    socket.on('connect',()=>socket.write(JSON.stringify(params)+'\n'))
    const chunks=[]
    let size=0
    socket.on('data',buf=>{
      size+=buf.length
      if(size>33000000)return fail(Error('oversize'))
      chunks.push(buf)
    })
    socket.on('end',()=>{
      try {
        const data=Buffer.concat(chunks), i=data.indexOf(10)
        if(i<0)throw Error('truncated')
        const reply=JSON.parse(data.subarray(0,i))
        if(!reply.ok)throw Error(reply.error)
        const result=reply.result
        if(params.op==='image'){
          const png=data.subarray(i+1)
          if(result.encoding!=='png'||result.bytes!==png.length||png.readUInt32BE(0)!==0x89504e47)
            throw Error('invalid_image')
          result.png=png
        }
        resolve(result)
      }catch(e){fail(e)}
    })
  })
}

export function bindTail({path,session,agentSession,provider,model,store,maxEdge=1024,
    maxHz=1,limit=20,now=()=>performance.now(),read=rpc,virtual=null,trace=null}) {
  if(![path,session,agentSession,provider,model].every(v=>typeof v==='string'&&v.length)
     ||!Number.isInteger(maxEdge)||maxEdge<1||maxEdge>16384||!(maxHz>0&&maxHz<=60)
     ||(limit!==null&&(!Number.isSafeInteger(limit)||limit<0)))throw Error('invalid_binding')
  let seenAction=0,live=true,last=null,next=0,force=0,busy=false,used=0
  const stats={checks:0,reads:0,attached:0,unchanged:0,limited:0,exhausted:0}
  let level=2, generation=0,rect=null,visible=null
  const enabled=r=>live && level!==0 && r.sessionId===agentSession && r.provider===provider && r.model===model
  async function status(signal){
    const state=await read(path,{op:'status',session},signal)
    if(live&&state.session===session&&state.suspended){
      raw=null;visible=null;cursor=undefined;last=null
      throw Error('suspended')
    }
    if(!live||state.session!==session||!state.active||!state.vision?.version){
      live=false
      throw Error('source_unavailable')
    }
    return state
  }
  const sketch=new Sketch()
  let raw,cursor,overviewPending=false
  Object.assign(stats,{outside:0,identical:0,overviewImages:0,overviewBytes:0,overviewFailures:0})
  function remember(version,state){
    last=version
    cursor=state?.seq
  }
  return {sketch,raw:()=>raw,enabled,stats,view:()=>visible??rect,
    status:()=>({live,level,rect,overviewPending,remaining:limit===null?null:limit-used,stats:{...stats}}),
    crop(value,overview=false){
      if(value!==null && (!Array.isArray(value)||value.length!==4||!value.every(Number.isFinite)||
        value.some(x=>x<0)||value[2]<=0||value[3]<=0||value[0]+value[2]>1.0000001||value[1]+value[3]>1.0000001))
        throw Error("invalid_crop")
      if(typeof overview!=='boolean'||(overview&&!value))throw Error('invalid_overview')
      if(overview&&limit!==null&&limit-used<2)throw Error('two_images_required')
      overviewPending=overview
      cursor=undefined
      visible=null;raw=null
      rect=value?.slice()??null
      generation++;last=null
    },
    level(value){
      if(!Number.isInteger(value)||value<0||value>3)throw Error('invalid_level')
      if(level!==value){generation++; level=value;last=null}
    },
    close(){live=false;raw=null;sketch.clear()},refresh(){force++},
    async sample(r,explicit=false){
      if(!enabled(r))throw Error('binding_changed')
      if(busy)throw Error('concurrent_request')
      if(limit!==null&&used>=limit){stats.exhausted++;return null}
      busy=true
      try{
        stats.checks++
        const requested=force,epoch=generation,overviewWanted=!explicit&&overviewPending&&(limit===null||limit-used>=2)
        const page=virtual?.page
        const state=page?null:await status(r.signal)
        const action=page?page.id+":"+page.seq:state.actionSeq??0
        if(!explicit&&!force&&last!==null&&now()<next&&seenAction===action&&(page||raw?.captureEpoch===state.captureEpoch)){stats.limited++;return null}
        const edge=[0,512,maxEdge,0][level]
        const t=now()
        let frame,overview,version
        const valid=()=>live&&epoch===generation&&(!page||virtual.page===page)
        if(page){
          if(overviewWanted){
            try{
              const source=await page.capture(null,0)
              const pair=await splitVirtual(source,rect,edge,r.signal)
              frame=pair.frame
              overview=pair.overview
            }catch{
              r.signal?.throwIfAborted()
              stats.overviewFailures++
              frame=await page.capture(rect,edge)
            }
          }else frame=await page.capture(rect,edge)
          version=page.id+":"+frame.version
        }else version=state.vision.version
        if(!valid())throw Error('source_changed')
        const comparable=!explicit&&last!==null&&!force&&!overviewWanted&&raw&&
          (page||raw.captureEpoch===state.captureEpoch)
        if(comparable&&last===version&&(!page||JSON.stringify([raw.size,raw.pixels])===JSON.stringify([frame.size,frame.pixels]))){
          stats.unchanged++;return null
        }
        if(!page&&comparable&&rect&&Number.isInteger(cursor)&&state.seq>cursor&&state.seq-cursor<=256){
          const batch=await read(path,{op:'events',session,since:cursor},r.signal).catch(()=>null)
          r.signal?.throwIfAborted()
          if(!valid())throw Error('source_changed')
          if(outsideCrop(batch,cursor,state,raw)){
            remember(version,state)
            stats.outside++;stats.unchanged++;return null
          }
        }
        stats.reads++
        if(!page){
          const image=(area,maxEdge)=>read(path,{op:'image',session,version,...(area?{rect:area}:{}),maxEdge,delivery:'binary'},r.signal)
          frame=await image(rect,edge)
          if(frame.session!==session||frame.version!==version||frame.captureEpoch!==state.captureEpoch)
            throw Error('frame_changed')
          if(overviewWanted){
            const wide=await image(null,512).catch(()=>null)
            r.signal?.throwIfAborted()
            if(wide?.session===session&&wide.version===version&&wide.captureEpoch===frame.captureEpoch)
              overview=wide.png
            else stats.overviewFailures++
          }
        }
        if(!valid())throw Error('source_changed')
        stats.captureMs=Math.round(now()-t)
        if(comparable&&frame.png.length&&
          JSON.stringify([raw.size,raw.pixels,raw.imageSize,raw.geometry])===
          JSON.stringify([frame.size,frame.pixels,frame.imageSize,frame.geometry])&&
          (frame.png.equals(raw.png)||(page&&raw.split&&!frame.split&&await samePixels(raw.png,frame.png,r.signal)))){
          if(!valid())throw Error('source_changed')
          r.signal?.throwIfAborted()
          remember(version,state)
          stats.identical++;stats.unchanged++;return null
        }
        const sample=trace?.add('sample',{request:r.traceId,page:page?.id,action,version,
          imageID:frame.imageID,crop:frame.pixels,viewport:frame.size,size:frame.imageSize,captureMs:stats.captureMs},frame.png)
        const data=await sketch.paint(frame,r.signal).catch(()=>{stats.drawErrors=(stats.drawErrors??0)+1;return frame.png})
        const attachment=await store.saveImage({data,mediaType:'image/png',name:'view.png'})
        let contextImage
        if(overview){
          try{contextImage=await store.saveImage({data:overview,mediaType:'image/png',name:'overview.png'})}
          catch{stats.overviewFailures++}
        }
        const stable=page?virtual.page===page:(await status(r.signal)).captureEpoch===state.captureEpoch
        if(!stable&&!page)throw Error('capture_changed')
        if(!live||epoch!==generation||!stable)throw Error('source_changed')
        return {sample:sample?.n,version,contextImage,attachment,pixels:frame.pixels,size:frame.size,imageSize:frame.imageSize,imageID:frame.imageID,begin(){
          if(contextImage){
            stats.overviewImages++;stats.overviewBytes+=overview.length
            stats.pngBytes=(stats.pngBytes??0)+overview.length;used++
          }
          stats.pngBytes=(stats.pngBytes??0)+data.length;stats.readyMs=Math.round(now()-t);used++;if(explicit){stats.programReads=(stats.programReads??0)+1;return}stats.attached++;next=now()+1000/maxHz
        },commit(){
          if(!live||epoch!==generation)return
          raw=frame
          if(frame.pixels?.length===4&&frame.size?.length===2){
            visible=frame.pixels.map((n,i)=>n/frame.size[i%2])
          }
          seenAction=action
          overviewPending=false
          remember(version,state)
          if(force===requested)force=0}}
      }finally{ /* held only during local sampling */ busy=false }
    }}
}
