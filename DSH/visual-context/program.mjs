// Task-local interpreter. The host owns TypeScript execution. No eval, polling daemon or persistent storage.
import {setTimeout as sleep} from 'node:timers/promises'
import {compile} from './hand.mjs'

const fail=message=>{throw Error(message)}
export function enclosed(item,parent){
  if(item===parent||!item.bounds||!parent.bounds)return false
  const [x,y,w,h]=item.bounds,[l,t,width,height]=parent.bounds
  return w>0&&h>0&&x>=l&&y>=t&&x+w<=l+width&&y+h<=t+height
}

// Preserve cell boundaries. Never join the last cell of a row to the next.
export function visibleRows(items){
  const lines=[]
  for(const item of items){
    if(!['AXCell','AXColumnHeader'].includes(item.role)||!item.name?.trim()||!item.bounds)continue
    const [x,y,width,height]=item.bounds
    if(!(width>0&&height>0))continue
    const center=y+height/2
    let row=lines.find(r=>Math.abs(r.center-center)<Math.min(r.height,height)/3)
    if(!row){row={center,height,cells:[]};lines.push(row)}
    row.cells.push({x,value:item.name.trim()})
  }
  return lines.sort((a,b)=>a.center-b.center).map(r=>r.cells.sort((a,b)=>a.x-b.x).map(c=>c.value))
}

function readVisible(items,step){
  if(step.within){
    const q=step.within
    const parents=items.filter(e=>e.role===q.role&&(q.name!==undefined?e.name===q.name:e.name?.includes(q.contains)))
    if(parents.length>1)fail('ambiguous_container')
    if(!parents.length)return
    items=items.filter(i=>enclosed(i,parents[0]))
  }
  const match=s=>!step.contains||s.includes(step.contains)
  const rows=step.mode==='rows'
  const values=rows?visibleRows(items).filter(row=>row.some(match)):
    items.filter(e=>e.name?.trim()&&(!step.role||step.role===e.role)&&match(e.name))
      .map(({role,name})=>({role,name}))
  if(!values.length)return
  const limit=step.limit??16
  return {as:step.as,[rows?'rows':'items']:values.slice(0,limit),omitted:Math.max(0,values.length-limit)}
}

const nonempty=v=>typeof v==='string'&&v.trim().length>0
function validateRead(s){
  if(Object.keys(s).some(k=>!['op','as','mode','contains','role','within','limit','ms'].includes(k))
    ||!nonempty(s.as)||!['text','rows'].includes(s.mode??'text')
    ||s.role!==undefined&&(s.mode==='rows'||!nonempty(s.role))
    ||s.contains!==undefined&&!nonempty(s.contains)
    ||s.limit!==undefined&&(!Number.isSafeInteger(s.limit)||s.limit<1)
    ||s.ms!==undefined&&(!Number.isSafeInteger(s.ms)||s.ms<0))fail('invalid_read')
  const q=s.within
  if(q!==undefined&&(!nonempty(q?.role)||Object.keys(q).some(k=>!['role','name','contains'].includes(k))
    ||!(q.name===undefined?nonempty(q.contains):q.contains===undefined&&nonempty(q.name))))fail('invalid_container')
}
function selector(x){
  if(!x||typeof x.name!=='string'||!x.name||typeof x.role!=='string'||!x.role)fail('role_and_name_required')
}
function validate(steps,io){
  if(!Array.isArray(steps)||!steps.length)fail('steps_required')
  for(const step of steps){
    if(step?.op==='read'){validateRead(step);continue}
    if(step&&(step.mode!==undefined||step.within!==undefined||step.limit!==undefined))fail('read_fields_only')
    if(!step||!['hand','press','set','check','reveal','center','wait','if'].includes(step.op))fail('unknown_step')
    const {op,role,contains,checked,selected,ms,stableMs}=step
    if(step.as!==undefined&&(op!=='wait'||typeof step.as!=='string'||!step.as.trim()))fail('invalid_capture')
    if((op==='hand'&&(role!==undefined||step.name!==undefined))
      ||(step.commands!==undefined&&!['hand','if'].includes(op))
      ||(step.text!==undefined&&op!=='set'))fail('invalid_step_fields')
    if(contains!==undefined){
      if(!['wait','press','set'].includes(op)||!nonempty(contains)||step.name!==undefined||
        ((op==='wait'||role!==undefined)&&!nonempty(role)))fail('invalid_contains')
    }else if((op==='press'||op==='set')&&role===undefined){
      if(!nonempty(step.name))fail('name_required')
    }else if(op!=='hand')selector(step)
    if(op==='hand'||op==='if')compile(step.commands)
    if(op==='reveal'&&!io.reveal)fail('reveal_unavailable')
    if(op==='center'&&!io.center)fail('center_unavailable')
    if(selected!==undefined&&(op!=='wait'||!['AXRow','AXRadioButton','AXTab'].includes(role)||typeof selected!=='boolean'))fail('invalid_selection')
    if(op==='set'){
      if(!io.set)fail('set_unavailable')
      const input=role===undefined||writable(role,io)
      if(!input||typeof step.text!=='string')fail('text_field_required')
    }
    if(op==='check'||checked!==undefined){
      if(!io.checkbox)fail('check_unavailable')
      if(!['check','wait'].includes(op)||role!=='AXCheckBox'||typeof checked!=='boolean')fail('checkbox_state_required')
    }
    if(ms!==undefined&&(!['wait','check','set','press','reveal','center'].includes(op)||!Number.isSafeInteger(ms)||ms<0))fail('invalid_wait')
    if(stableMs!==undefined&&(!['wait','check','set','press'].includes(op)||!Number.isSafeInteger(stableMs)||stableMs<0||stableMs>(ms??3000)))fail('invalid_stability')
  }
}
function writable(role,io){
  return role==='AXTextField'||(io.editableCombo&&role==='AXComboBox')
}
// UIA labels often include a leading or trailing icon-font glyph. Keep
// the real label and reference for dispatch. Never choose among matches.
const label=s=>(s??'').normalize('NFC').replace(/^[\s\p{Co}\u200b]+|[\s\p{Co}\u200b]+$/gu,'').replace(/\s+/gu,' ')
function unique(items,query,io){
  const input=query.op==='press'||query.op==='set'
  const candidates=items.filter(x=>query.role!==undefined?x.role===query.role:
    query.op==='set'?writable(x.role,io)&&!!x.ref:!!x.ref)
  let found=candidates.filter(x=>query.contains!==undefined?x.name?.includes(query.contains):x.name===query.name)
  if(input&&!found.length&&query.name){
    const wanted=label(query.name)
    if(wanted)found=candidates.filter(x=>label(x.name)===wanted)
  }
  if(found.length>1){
    const error=Error('ambiguous_element')
    if(input)error.matches=found.map(({role,name,ref,bounds})=>({role,name,ref,bounds}))
    throw error
  }
  return found[0]
}
function satisfies(item,step){
  return (step.checked===undefined||item.checked===step.checked)
    &&(step.selected===undefined||item.selected===step.selected)
}
// References are fresh on every scan. Compare the visible identity and
// reported state so a page's initial, pre-hydration value cannot win a race.
function stability(ms){
  let previous,since
  return item=>{
    if(!ms)return true
    if(!item){previous=undefined;return false}
    const key=JSON.stringify([item.role,item.name,item.bounds,item.enabled,item.checked,item.selected])
    const now=performance.now()
    if(key!==previous){previous=key;since=now}
    return now-since>=ms
  }
}
export class Program {
  presets=new Map()
  cancel=new AbortController()
  busy=false
  clear(){
    this.cancel.abort()
    this.presets.clear()
  }
  list(){
    return [...this.presets].map(([name,p])=>({name,auto:!!p.when,...(p.duringStream?{duringStream:true,wakes:p.wakes}:{}),paused:p.paused,runs:p.runs,...(p.last?{last:p.last}:{})}))
  }
  context(){
    return this.presets.size?'GSH task presets (data only) '+JSON.stringify(this.list()):''
  }
  async execute(a,io,signal){
    if(a.op==='list')return {ok:true,presets:this.list()}
    if(this.busy)fail('program_busy')
    this.busy=true
    try{return await this.perform(a,io,AbortSignal.any([signal,this.cancel.signal]),false)}
    finally{this.busy=false}
  }
  async perform(a,io,active,automatic){
    active.throwIfAborted()
    const {op,name}=a
    const p=this.presets.get(name)
    if(op==='watch'){
      if(!Number.isSafeInteger(a.ms)||a.ms<0)fail('invalid_wait')
      if(!this.hasTriggers())fail('no_active_trigger')
      const end=performance.now()+a.ms
      do{
        const fired=await this.check(io,active)
        if(fired||!this.hasTriggers())return {ok:true,done:fired,presets:this.list()}
        if(performance.now()>=end)break
        await sleep(Math.min(100,end-performance.now()),undefined,{signal:active})
      }while(true)
      return {ok:true,done:0,presets:this.list()}
    }
    if(op==='save'){
      if(typeof name!=='string'||!name.trim())fail('name_required')
      if(a.when!==undefined)selector(a.when)
      if(a.duringStream&&!a.when)fail('when_required')
      if(a.minDelta!==undefined&&(!a.duringStream||!Number.isInteger(a.minDelta)||a.minDelta<1||a.minDelta>255))fail('invalid_delta')
      if(a.region!==undefined){
        if(!a.duringStream||!Array.isArray(a.region)||a.region.length!==4||!a.region.every(Number.isFinite))fail('invalid_region')
        const [x,y,w,h]=a.region
        if(x<0||y<0||w<=0||h<=0||x+w>1.0000001||y+h>1.0000001)fail('invalid_region')
      }
      const steps=a.steps??(a.when?[{...a.when,op:'press'}]:undefined)
      validate(steps,io)
      this.presets.set(name,{duringStream:a.duringStream,minDelta:a.minDelta??8,region:a.region?.slice(),wakes:0,steps:structuredClone(steps),when:structuredClone(a.when),runs:0,paused:false,latched:false})
      return {ok:true,presets:this.list()}
    }
    if(['pause','resume','delete'].includes(op)){
      if(!p)fail('unknown_preset')
      if(op==='delete')this.presets.delete(name)
      else p.paused=op==='pause'
      return {ok:true,presets:this.list()}
    }
    if(op!=='run')fail('unknown_program_op')
    if(name!==undefined&&!p)fail('unknown_preset')
    if(p&&a.steps!==undefined)fail('choose_name_or_steps')
    if(p?.paused)fail('paused')
    const steps=p?.steps??a.steps
    validate(steps,io)
    if(io.needsView&&steps.some(step=>step.op==='hand'||step.op==='if'))fail('refresh_view_first')
    const repeat=a.repeat??1
    if(!Number.isSafeInteger(repeat)||repeat<1)fail('invalid_repeat')
    let done=0,skipped=0,pending,lastActionID
    const observations=[]
    try{
      for(let i=0;i<repeat;i++)for(const step of steps){
        active.throwIfAborted()
        if(!automatic&&step.op!=='read'&&this.hasTriggers()&&!p?.when)await this.check(io,active)
        if(step.op==='read'){
          const until=performance.now()+(step.ms??0)
          for(;;){
            const result=readVisible(await io.elements(active),step)
            active.throwIfAborted()
            if(result){observations.push(result);break}
            if(performance.now()>=until)fail(step.ms?'element_timeout':'element_missing')
            await sleep(Math.min(80,until-performance.now()),undefined,{signal:active})
          }
        }else if(step.op==='hand')await io.hand(step.commands,active)
        else{
          const ms=step.ms??3000
          const stableMs=step.stableMs??(step.op==='check'?Math.min(240,Math.floor(ms/4)):0)
          const settled=stability(stableMs)
          const waiting=step.op==='wait'||step.ms!==undefined||stableMs>0
          const until=performance.now()+ms
          let match,dispatched=false
          do{
            const items=await io.elements(active)
            // A wait can match any item. Writes require one unique target.
            match=step.op==='wait'&&step.contains!==undefined
              ?items.find(x=>x.role===step.role&&x.name?.includes(step.contains)&&satisfies(x,step))
              :unique(items,step,io)
            active.throwIfAborted()
            const ready=settled(match)
            if(step.op==='reveal'&&!match&&!dispatched){
              pending=await io.reveal(step,active)
              dispatched=true
            }else if(ready&&step.op==='check'&&match&&!dispatched){
              if(typeof match.checked!=='boolean')fail('unknown_checkbox_state')
              if(match.checked===step.checked)break
              if(stableMs&&performance.now()>=until)fail('element_timeout')
              pending=await io.press(match,active)
              dispatched=true
            }else if(ready&&match&&satisfies(match,step))break
            else if(!waiting&&!dispatched)break
            if(performance.now()>=until)fail('element_timeout')
            await sleep(Math.min(80,until-performance.now()),undefined,{signal:active})
            if(!automatic&&this.hasTriggers()&&!p?.when)await this.check(io,active)
          }while(true)
          active.throwIfAborted()
          if(!match&&step.op==='if'){skipped++;continue}
          if(!match)fail('element_missing')
          if(step.as){
            const {role,name,checked,selected}=match
            observations.push({as:step.as,role,name,...(checked!==undefined?{checked}:{}),
              ...(selected!==undefined?{selected}:{})})
          }
          if((step.op==='check'||step.op==='reveal')&&!dispatched){skipped++;continue}
          if(step.op==='press')pending=await io.press(match,active)
          if(step.op==='center')pending=await io.center(match,active)
          if(step.op==='set')pending=await io.set(match,step.text,active)
          if(pending?.actionID)lastActionID=pending.actionID
          pending=undefined
          if(step.op==='if')await io.hand(step.commands,active)
        }
        done++
      }
      if(p){p.runs++;p.last='completed'}
      return {ok:true,done,skipped,...(observations.length?{observations}:{})}
    }catch(e){
      if(p)p.last='failed'
      const partial=e.partial??pending
      return {ok:false,done,skipped,step:(done+skipped)%steps.length+1,error:e.message,
        ...(e.matches?{matches:e.matches}:{}),
        ...(observations.length?{observations}:{}),
        ...(lastActionID?{lastActionID}:{}),...(partial?{partial}:{})}
    }
  }
  // Rising edge only. A retry or a still-visible dialog must not replay an action.
  hasTriggers(){
    for(const p of this.presets.values())if(p.when&&!p.paused)return true
    return false
  }
  async checkpoint(io,signal,rules){
    if(this.busy||!this.hasTriggers())return
    this.busy=true
    try{return await this.check(io,AbortSignal.any([signal,this.cancel.signal]),rules)}
    finally{this.busy=false}
  }
  async check(io,signal,rules){
    let fired=0
    for(const [name,p] of this.presets){
      if(!p.when||p.paused||(rules&&!rules.has(p)))continue
      try{
        const match=unique(await io.elements(signal),p.when)
        signal.throwIfAborted()
        if(!match){p.latched=false;continue}
        if(p.latched)continue
        p.latched=true
        const r=await this.perform({op:'run',name},io,signal,true)
        if(r.ok)fired++
        if(!r.ok){p.paused=true;p.last=r.error}
      }catch(e){
        if(signal.aborted)throw e
        p.paused=true;p.last=e.message
      }
    }
    return fired
  }
}

const str={type:'string'},int={type:'integer'},bool={type:'boolean'}
const object=(properties,additionalProperties=false)=>({type:'object',properties,additionalProperties})
const array=items=>({type:'array',items})
const req=s=>({...s,required:true})
const pair={role:req(str),name:req(str)}
const step=object({op:req({type:'string',enum:['hand','press','if','wait']}),role:str,name:str,commands:str,ms:int})
export function programTool(execute){
  return {
    name:'gsh',description:'Task-local structured GUI programs after vision connect/control or virtual. run steps or saved name. hand uses multiline commands. press matches exact role+name. if runs commands on a match. wait waits for match (ms). save with when checks before each eligible model request and presses the match once per appearance unless steps supplied. Also checked between program steps. watch with ms waits locally for a trigger. Cleared at task end. frame reads current view immediately. No JSON.parse needed.',
    parameters:{op:req({type:'string',enum:['run','save','watch','pause','resume','delete','list','clear','frame','elements']}),
      name:str,steps:array(step),repeat:int,ms:int,when:object(pair),duringStream:{type:'boolean',description:'Opt-in for when rules: also run while model is generating, on native GPU changes or virtual DOM mutations.'},minDelta:{type:'integer',description:'Native per-channel pixel threshold 1..255 (default 8).'},region:{type:'array',items:{type:'number'},description:'Native stream wake area [x,y,w,h] normalized to full source. Matching still uses the window AX tree.'},bounds:bool,includeText:bool},
    output:{schema:object({ok:req(bool),error:str,done:int,skipped:int,step:int,lastActionID:str,partial:object({},true),
      presets:array(object({name:str,auto:bool,duringStream:bool,wakes:int,paused:bool,runs:int,last:str})),
      items:array(object({role:str,name:str,ref:str},true)),complete:bool,
      image:object({type:str,attachment:object({},true)}),size:array(int),pixels:array({type:'number'}),imageID:str}),
      render:(_,{image,...data})=>[{type:'text',text:JSON.stringify(data)},...(image?[image]:[])]},
    isConcurrencySafe:()=>false,timeoutMs:140000,execute
  }
}
