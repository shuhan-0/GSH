// The Windows provider only issues combo box refs for writable Value patterns.
export const textEntry=e=>e.role==='AXTextField'||e.role==='AXComboBox'

// Session commands are read from the user's terminal, never from model text.
// A revision invalidates any decision made before a pause or a correction.
export class Intervention {
  #stop=new AbortController()
  #resume
  #log
  revision=0
  note=''
  constructor(parent,log){
    this.signal=AbortSignal.any([parent,this.#stop.signal])
    this.#log=log
  }
  command(line){
    if(this.signal.aborted)return
    if(line==='stop'){
      this.#stop.abort(Error('user_stopped'))
      this.#resume?.()
    }else if(line==='pause'&&!this.#resume){
      this.revision++
      this.paused=new Promise(resolve=>{this.#resume=resolve})
      this.#log({event:'pause_requested'})
    }else if(line==='resume'&&this.#resume){
      this.#resume()
      this.#resume=undefined
      this.paused=undefined
      this.#log({event:'resumed'})
    }else if(line.startsWith('+ ')&&line.slice(2).trim()){
      this.note=line.slice(2).trim()
      this.revision++
      this.#log({event:'goal_updated'})
    }
  }
  async checkpoint(){
    while(this.paused){
      this.signal.throwIfAborted()
      const release=()=>this.#resume?.()
      this.signal.addEventListener('abort',release,{once:true})
      try{await this.paused}finally{this.signal.removeEventListener('abort',release)}
    }
    this.signal.throwIfAborted()
    return this.revision
  }
}
export const commandLine=line=>['pause','resume','stop'].includes(line)||line.startsWith('+ ')

// Reuse GSH's task-local program interpreter and existing step validation.
// A condition only controls visibility in the menu. No auto-trigger is armed.
export function taskPresets(catalog,presets,literals){
  const configured=presets.map(p=>{
    if(!p?.preset)return p
    if(p.steps!==undefined)throw Error('choose_preset_or_steps')
    const plan=catalog.expand(p.preset,p.args)
    return {...plan,name:plan.id,...p,steps:plan.steps}
  })
  for(const {id,offer} of catalog.list()){
    if(!offer||configured.some(p=>p?.preset===id))continue
    const entries=Object.entries(offer.args??{})
    if(entries.some(([,v])=>v==='$literal')&&literals.length!==1)continue
    const args=Object.fromEntries(entries.map(([k,v])=>[k,v==='$literal'?literals[0]:v]))
    const plan=catalog.expand(id,args)
    configured.push({...plan,name:id,when:offer.when,args})
  }
  return configured
}

export async function registerPresets(client,presets,signal){
  const names=new Set()
  for(const p of presets){
    if(typeof p?.name!=='string'||!p.name.trim()||names.has(p.name))throw Error('invalid or duplicate preset')
    if(p.when&&(!p.when.role||!p.when.name))throw Error('preset condition requires role and name')
    const status=await client.call('gsh',{op:'save',name:p.name,steps:p.steps},signal)
    if(!status.ok)throw Error(status.error||'preset unavailable')
    names.add(p.name)
  }
}
export function presetChoices(presets,items){
  return presets.filter(p=>!p.when||items.filter(e=>e.role===p.when.role&&e.name===p.when.name&&e.enabled!==false).length===1)
    .map(p=>({title:'Run '+(p.description||p.name)+(p.args?' '+JSON.stringify(p.args):''),
      action:{op:'preset',name:p.name,steps:p.steps,context:p.context}}))
}
