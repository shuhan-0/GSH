import {execFile} from 'node:child_process'
import {fileURLToPath} from 'node:url'
import {createHash} from 'node:crypto'
import {existsSync} from 'node:fs'
import {join} from 'node:path'

export function renderer(name){
  if(process.platform!=='win32')return fileURLToPath(new URL('./gsh-'+name,import.meta.url))
  const file='gsh-windows.exe',local=fileURLToPath(new URL('./'+file,import.meta.url))
  if(existsSync(local))return local
  const project=fileURLToPath(new URL('../../',import.meta.url))
  if(existsSync(join(project,file)))return join(project,file)
  const home=process.env.GSH_HOME??join(project,'build','windows')
  return join(home,file)
}
export function renderArgs(args){
  return process.platform==='win32'?['--render',...args]:args
}

// Only skip if the event stream proves continuous coverage through this status.
export function outsideCrop(batch,since,state,raw){
  if(!raw||raw.captureEpoch!==state.captureEpoch||!Array.isArray(raw.pixels)||raw.pixels.length!==4||
    !Array.isArray(raw.size)||raw.size.length!==2||
    !Array.isArray(state.size)||state.size.length!==2||!state.size.every((v,i)=>v===raw.size[i])||
    batch?.gap!==false||!Array.isArray(batch.events)||batch.seq<state.seq)return false
  const [l,t,w,h]=raw.pixels
  let cursor=since,version,content
  for(const e of batch.events){
    if(cursor===state.seq)break
    if(e.seq!==++cursor)return false
    if(e.kind!=='change')continue
    const p=e.pixels
    if(!Array.isArray(p)||p.length!==4||!p.every(Number.isInteger))return false
    const [x,y,width,height]=p
    if(x<0||y<0||width<1||height<1||x+width>state.size[0]||y+height>state.size[1])return false
    if(x<l+w&&l<x+width&&y<t+h&&t<y+height)return false
    version=e.version
    content=e.content
  }
  return cursor===state.seq&&version===state.vision.version&&content===state.content
}

export function samePixels(a,b,signal){
  return new Promise(resolve=>{
    const child=execFile(renderer('views'),renderArgs(['equal',String(a.length)]),{signal,windowsHide:true,timeout:3000},
      (err,data)=>resolve(!err&&data.trim()==='1'))
    child.stdin.on('error',()=>{})
    child.stdin.write(a)
    child.stdin.end(b)
  })
}

export async function splitVirtual(frame,rect,edge,signal){
  const buf=await new Promise((resolve,reject)=>{
    const child=execFile(renderer('views'),renderArgs([...rect,edge].map(String)),{signal,windowsHide:true,encoding:'buffer',maxBuffer:96*1024*1024,timeout:10000},
      (err,data)=>err?reject(err):resolve(data))
    child.stdin.on('error',()=>{})
    child.stdin.end(frame.png)
  })
  const n=buf.indexOf(10)
  const [x,y,w,h,length]=JSON.parse(buf.subarray(0,n))
  const overview=buf.subarray(n+1,n+1+length)
  const png=buf.subarray(n+1+length)
  const version=createHash('sha256').update(png).digest('hex')
  const pixels=[x,y,w,h].map((p,i)=>p*frame.size[i%2]/frame.imageSize[i%2])
  return {overview,frame:{...frame,split:true,version,imageID:version.slice(0,12),pixels,png,
    imageSize:[png.readUInt32BE(16),png.readUInt32BE(20)]}}
}
