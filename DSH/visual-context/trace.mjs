import {performance} from 'node:perf_hooks'
import {mkdtemp,readFile,writeFile} from 'node:fs/promises'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {rpc} from './tail.mjs'

export class Trace {
  constructor(){this.reset(false)}
  reset(recording){
    this.recording=recording
    this.rows=[]
    this.images=new Map()
    this.bytes=0
    this.lost=0
    this.evicted=0
    this.started=performance.now()
    this.cursor=0
    this.seq=0
  }
  add(kind,fields={},png){
    const row={n:++this.seq,ms:Math.round(performance.now()-this.started),kind,...fields}
    if(this.recording&&png){
      this.images.set(row.n,png)
      this.bytes+=png.length
    }
    this.rows.push(row)
    if(this.rows.length>256){
      const old=this.rows.shift()
      this.lost++
      if(this.images.has(old.n))this.remove(old.n)
    }
    while(this.bytes>24*1024*1024)this.remove(this.images.keys().next().value)
    return row
  }
  remove(id){this.bytes-=this.images.get(id).length;this.images.delete(id);this.evicted++}
  status(){return {recording:this.recording,events:this.rows.length,frames:this.images.size,lost:this.lost,evicted:this.evicted}}
  async native(path,session,signal){
    const batch=await rpc(path,{op:'events',session,since:this.cursor},signal)
    if(batch.gap)this.add('gap')
    this.cursor=batch.seq
    for(const event of batch.events){
      if(!event.kind?.startsWith('dispatch.'))continue
      const receipt=await rpc(path,{op:'receipt',session,action_id:event.action_id},signal).catch(()=>null)
      this.add('action',{op:event.kind.slice(9),actionID:event.action_id,timing:receipt?.timing,sourceSeq:event.seq})
    }
  }
  async export(){
    const template=await readFile(new URL('./inspector.html',import.meta.url),'utf8')
    const payload=JSON.stringify({...this.status(),rows:this.rows,images:Object.fromEntries([...this.images].map(([n,p])=>[n,p.toString('base64')]))}).replaceAll('<','\\u003c')
    const path=join(await mkdtemp(join(tmpdir(),'gsh-inspector-')),'Inspector.html')
    await writeFile(path,template.replace('/*TRACE*/null',()=>payload),{mode:0o600})
    return {path,...this.status()}
  }
}
