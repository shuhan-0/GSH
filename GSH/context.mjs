import {randomUUID} from 'node:crypto'
import {setTimeout as sleep} from 'node:timers/promises'

function row({role,name,enabled,checked,selected}){
  const flags={}
  if(enabled===false)flags.enabled=false
  if(typeof checked==='boolean')flags.checked=checked
  if(typeof selected==='boolean')flags.selected=selected
  return Object.keys(flags).length?[role,name??'',flags]:[role,name??'']
}
function select(entry,{role,contains}={}){
  return role||contains?entry.rows.filter(([r,n])=>(!role||r===role)&&(!contains||n.includes(contains))):entry.visible
}
function subtract(left,right){
  const counts=new Map()
  for(const r of right){
    const k=JSON.stringify(r)
    counts.set(k,(counts.get(k)??0)+1)
  }
  return left.filter(r=>{
    const k=JSON.stringify(r),n=counts.get(k)
    if(!n)return true
    counts.set(k,n-1)
    return false
  })
}
function page(rows,limit=16,budget=1800){
  const items=[]
  let clipped
  for(const r of rows){
    if(items.length>=limit)break
    budget-=JSON.stringify(r).length+1
    if(budget<0){
      if(!items.length){
        items.push([r[0],Array.from(r[1]).slice(0,90).join(''),{...r[2],clipped:true}])
        clipped=true
      }
      break
    }
    items.push(r)
  }
  return {items,omitted:rows.length-items.length||undefined,clipped}
}

export class Journal {
  entries=new Map()
  get(id){
    const e=this.entries.get(id)
    if(!e)throw Error('snapshot_expired')
    return e
  }
  record(scan,{since,filter}={},until,observations){
    const base=since?this.get(since):null
    const scope=JSON.stringify([filter?.role,filter?.contains])
    const snapshot=randomUUID(),complete=scan.complete===true
    const rows=[],visible=[]
    for(const item of scan.items){
      if(!item.name&&!item.ref&&item.role!=='AXDocument')continue
      const r=row(item)
      rows.push(r)
      if(item.role==='AXDocument'||item.ref&&item.role!=='AXRow')visible.push(r)
    }
    const entry={scope,rows,visible,complete,until,observations}
    this.entries.set(snapshot,entry)
    if(this.entries.size>64)this.entries.delete(this.entries.keys().next().value)
    const out={snapshot,complete,until}
    if(until?.item)out.until={...until,item:page([until.item],1,480).items[0]}
    if(observations&&JSON.stringify(observations).length>1600)out.observationsStored=observations.length
    const current=select(entry,filter),limit=filter?.limit
    if(base?.complete&&complete&&base.scope===scope){
      out.since=since
      const prev=select(base,filter)
      if(JSON.stringify(current)===JSON.stringify(prev))return {...out,sameRows:true}
      const a=page(subtract(current,prev),limit,900),b=page(subtract(prev,current),limit,900)
      if(a.items.length||b.items.length)return {...out,added:a.items,removed:b.items,
        omitted:(a.omitted??0)+(b.omitted??0)||undefined,clipped:a.clipped||b.clipped}
      out.reordered=true
    }
    return {...out,...page(current,limit)}
  }
  recall({snapshot,raw,filter,offset=0}){
    const e=this.get(snapshot),out={snapshot,historical:true}
    if(raw){
      const body=JSON.stringify({rows:e.rows,observations:e.observations,until:e.until})
      const low=i=>/[\uDC00-\uDFFF]/.test(body[i])
      if(offset>=body.length||low(offset))throw Error('invalid_offset')
      let end=offset+3200
      if(low(end))end--
      return {...out,offset,chunk:body.slice(offset,end),next:end<body.length?end:undefined}
    }
    const rows=select(e,filter)
    if(offset&&offset>=rows.length)throw Error('invalid_offset')
    const p=page(rows.slice(offset),filter?.limit)
    return {...out,complete:e.complete,...p,next:p.omitted?offset+p.items.length:undefined}
  }
}

export async function observe(read,{until,timeoutMs=3000},signal,skip=false){
  const end=performance.now()+timeoutMs
  let subscription,cursor=0
  try{
    for(;;){
      signal.throwIfAborted()
      const scan=await read({op:'ax'},signal)
      if(!until)return {scan}
      if(skip)return {scan,outcome:{skipped:true}}
      for(const [index,q] of until.entries()){
        const hit=scan.items.find(i=>i.role===q.role&&(q.name?i.name===q.name:i.name?.includes(q.contains))&&
          ['enabled','checked','selected'].every(k=>q[k]===undefined||q[k]===i[k]))
        if(hit)return {scan,outcome:{index,item:row(hit)}}
      }
      if(performance.now()>=end)return {scan,outcome:{timeout:true}}
      if(subscription===undefined){
        const sub=await read({op:'subscribe',ttl:Math.ceil(timeoutMs/1000)+2,policy:'events',hz:12},signal).catch(()=>null)
        subscription=sub?.subscription??null
      }
      const waitMs=Math.max(1,Math.min(160,Math.ceil(end-performance.now())))
      const batch=subscription&&await read({op:'next',subscription,since:cursor,waitMs},signal).catch(()=>null)
      if(batch)cursor=batch.cursor
      else await sleep(waitMs,undefined,{signal})
    }
  }finally{
    if(subscription)await read({op:'unsubscribe',subscription}).catch(()=>{})
  }
}
