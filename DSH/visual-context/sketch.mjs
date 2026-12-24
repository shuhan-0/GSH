import {spawn} from 'node:child_process'
import {mkdtemp,writeFile,unlink,rmdir,mkdir} from 'node:fs/promises'
import {renderer,renderArgs} from './views.mjs'
import {join} from 'node:path'
import {tmpdir,homedir} from 'node:os'
import {randomUUID} from 'node:crypto'

const full=[0,0,1,1]
async function render(job,png,signal){
  const dir=await mkdtemp(join(tmpdir(),'gsh-draw-')), file=join(dir,'job.json')
  try{
    await writeFile(file,JSON.stringify(job))
    signal.throwIfAborted()
    return await new Promise((resolve,reject)=>{
      const child=spawn(renderer('sketch'),renderArgs([file]),{signal,windowsHide:true,stdio:['pipe','pipe','ignore']})
      const chunks=[]
      child.on('error',reject)
      child.stdin.on('error',()=>{})
      child.stdout.on('data',buf=>{
        if(job.window)resolve(child)
        else chunks.push(buf)
      })
      child.on('close',code=>{
        if(code||!chunks.length)reject(Error(job.window?'overlay_unavailable':'render_failed'))
        else resolve(Buffer.concat(chunks))
      })
      if(png)child.stdin.end(png)
    })
  }finally{await unlink(file).catch(()=>{});await rmdir(dir).catch(()=>{})}
}
export function viewOf(frame){
  return frame.pixels.map((n,i)=>n/frame.size[i%2])
}
function coords(words){
  const p=words.map(Number)
  if(!p.every(n=>n>=0&&n<=1000))throw Error('invalid_point')
  return p.map(n=>n/1000)
}
export class Sketch {
  marks=[]
  visible=true
  close(){this.panel?.stdin.end();this.panel=null}
  clear(){this.close();this.marks=[];this.visible=true}
  get status(){return {marks:this.marks.length,visible:this.visible,screen:!!this.panel}}
  async paint(frame,signal){
    if(!this.visible||!this.marks.length)return frame.png
    return render({marks:this.marks,view:viewOf(frame),crop:full},frame.png,signal)
  }
  async edit(commands,frame,state,signal,lifetime=signal){
    const view=viewOf(frame)
    let marks=this.marks.slice(),visible=this.visible,screen=!!this.panel,crop,color=0xe33647,width=3
    if(!commands?.trim())throw Error('commands_required')
    for(const line of commands.trim().split(/\n+/)){
      const [kind,...args]=line.trim().split(/\s+/)
      if(kind==='undo'){marks.pop();continue}
      if(kind==='clear'){marks=[];screen=false;continue}
      if(kind==='show'||kind==='hide'){visible=kind==='show';if(!visible)screen=false;continue}
      if(kind==='screen'){if(!['on','off'].includes(args[0]))throw Error('screen_on_or_off');screen=args[0]==='on';continue}
      if(kind==='color'&&/^#[\da-f]{6}$/i.test(args[0])){color=parseInt(args[0].slice(1),16);continue}
      if(kind==='width'&&+args[0]>0&&+args[0]<=100){width=+args[0];continue}
      if(kind==='export'){
        crop=args.length?coords(args):full
        if(crop.length!==4||crop[0]>=crop[2]||crop[1]>=crop[3])throw Error('invalid_export')
        continue
      }
      const text=kind==='text'?args.splice(2).join(' '):undefined
      if(kind==='text'?(!text||args.length!==2):kind==='pen'?(args.length<4||args.length%2):
        (!['rect','arrow','oval','line'].includes(kind)||args.length!==4))throw Error('invalid_sketch_command')
      const points=coords(args).map((n,i)=>view[i%2]+n*view[2+i%2])
      const scale=Math.max(frame.size[0]*view[2],frame.size[1]*view[3])/Math.max(...frame.size)
      marks.push({kind,text,points,color,width:(text?21:width)*scale})
    }
    if(screen&&(!state.window||state.desktop))throw Error('screen_requires_single_native_window')
    const result={imageID:frame.imageID}
    if(crop){
      const png=await render({marks,view,crop},frame.png,signal)
      const dir=this.exportDir??join(homedir(),'.dsh','gsh-exports')
      await mkdir(dir,{recursive:true,mode:0o700})
      result.path=join(dir,randomUUID()+'.png')
      result.size=[png.readUInt32BE(16),png.readUInt32BE(20)]
      signal.throwIfAborted()
      await writeFile(result.path,png,{mode:0o600})
    }
    signal.throwIfAborted()
    const panel=screen&&marks.length?await render({marks,view:full,crop:full,window:state.window},null,lifetime):null
    if(signal.aborted){panel?.stdin.end();signal.throwIfAborted()}
    this.close()
    this.panel=panel
    panel?.once('close',()=>{if(this.panel===panel)this.panel=null})
    this.marks=marks
    this.visible=visible
    return {...result,...this.status}
  }
}
