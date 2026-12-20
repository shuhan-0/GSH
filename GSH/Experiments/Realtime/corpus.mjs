// Per-episode, append-only. A decision, dispatch receipt, and observed
// successor are distinct records. A missing successor is never synthesized.
import {appendFileSync,mkdirSync,writeFileSync} from 'node:fs'
import {join} from 'node:path'
import {randomUUID,createHash} from 'node:crypto'

export class Episode {
  started=performance.now()
  id=randomUUID()
  status='interrupted'
  constructor(root,task,engine){
    this.dir=join(root,this.id)
    mkdirSync(root,{recursive:true})
    mkdirSync(this.dir)
    this.record({event:'start',schema:1,id:this.id,utc:new Date().toISOString(),task,engine})
  }
  record(e){
    if(e.event==='answer')this.status='answered'
    if(e.event==='task_error'||e.event==='step_budget_exhausted')this.status='failed'
    if(e.event==='user_stopped')this.status='stopped'
    appendFileSync(join(this.dir,'events.jsonl'),JSON.stringify({...e,msFromStart:Math.round(performance.now()-this.started)})+'\n')
  }
  observe(screen,frame,tree,receipt,afterStep){
    const image=screen.number+'.png'
    writeFileSync(join(this.dir,image),frame.png,{flag:'wx'})
    this.record({event:'frame',screen:screen.number,image,afterStep,receipt,title:screen.title,
      sha256:createHash('sha256').update(frame.png).digest('hex'),size:frame.size,pixels:frame.pixels,
      imageID:frame.imageID,complete:tree.complete,keyboardReady:tree.keyboardReady,
      controls:screen.controls.map(x=>tree.items.indexOf(x)),items:tree.items})
  }
  features(step,heads){
    for(const {slot,chosen,hidden,scores} of heads??[]){
      const file=step+'-'+slot+'.f32'
      writeFileSync(join(this.dir,file),hidden,{flag:'wx'})
      this.record({event:'head',step,slot,chosen,file,scores})
    }
  }
  end(){
    this.record({event:'end',status:this.status,verdict:'ungraded'})
  }
}
