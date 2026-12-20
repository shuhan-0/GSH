// One catalog for the CLI, local model and MCP. Package IDs are data, not
// file paths. Definitions compile to the same Program steps as inline runs.
import {readFile,readdir} from 'node:fs/promises'
import {homedir} from 'node:os'
import {join,resolve} from 'node:path'
import {fileURLToPath} from 'node:url'
import {compile} from '../DSH/visual-context/hand.mjs'

const builtins=fileURLToPath(new URL('./Presets/',import.meta.url))
const identifier=/^[A-Za-z][\w-]*$/
const kinds={string:v=>typeof v==='string',integer:Number.isSafeInteger,boolean:v=>typeof v==='boolean'}
const record=value=>value!==null&&typeof value==='object'&&!Array.isArray(value)
// Surface possible pairings, not a chosen action. No goal or field values.
export function adjoiningButton(field,buttons){
  if(!field.bounds)return
  const [x,y,w,h]=field.bounds
  const near=buttons.filter(b=>{
    if(b.role!=='AXButton'||!b.name||!b.bounds)return false
    const [left,top,,height]=b.bounds
    return Math.abs(left-x-w)<=Math.max(14,h/2)&&Math.abs(top+height/2-y-h/2)<=Math.max(6,h/3)
  })
  return near.length===1?near[0]:undefined
}
export function formOptions(items){
  const unique=x=>items.filter(e=>e.role===x.role&&e.name===x.name).length===1
  const enabled=items.filter(x=>x.ref&&x.enabled!==false&&x.name)
  const fields=enabled.filter(x=>['AXTextField','AXComboBox'].includes(x.role))
  const links=fields.map(field=>[field,adjoiningButton(field,enabled)])
  return links.filter(([f,b])=>b&&unique(f)&&unique(b)&&links.filter(pair=>pair[1]===b).length===1)
    .map(([f,b])=>({preset:'ui@1.0.0/submit',args:{role:f.role,field:f.name,button:b.name},required:['value']}))
}
function requireValue(ok,reason){if(!ok)throw Error(reason)}
function substitute(value,args){
  if(typeof value!=='string'||!value.startsWith('$'))return value
  if(value.startsWith('$$'))return value.slice(1)
  const key=value.slice(1)
  requireValue(Object.hasOwn(args,key),'unbound_parameter '+key)
  return args[key]
}
function bind(fields,args){
  requireValue(record(fields),'invalid_arguments')
  return Object.fromEntries(Object.entries(fields).map(([k,v])=>[k,substitute(v,args)]))
}
function hand(tokens,args){
  const [op,...values]=tokens
  const params=values.map(v=>substitute(v,args))
  // Never splice a parameter into the command language as source text.
  if(op==='type'&&params.length===1&&typeof params[0]==='string')return 'type '+JSON.stringify(params[0])
  requireValue(['move','click','scroll','drag','wait','zoom','full'].includes(op)
    &&params.every(Number.isFinite),'invalid_motion')
  return [op,...params].join(' ')
}

export class Catalog {
  #items=new Map()
  constructor(packages){
    for(const pack of packages){
      requireValue(pack?.gsh===1&&typeof pack.name==='string'&&identifier.test(pack.name)
        &&typeof pack.version==='string'&&/^\d+\.\d+\.\d+$/.test(pack.version)&&record(pack.presets),'invalid_package')
      for(const [key,p] of Object.entries(pack.presets)){
        const id=pack.name+'@'+pack.version+'/'+key
        requireValue(!this.#items.has(id),'duplicate_preset '+id)
        requireValue(identifier.test(key)&&typeof p?.description==='string'&&p.description.trim()
          &&Array.isArray(p.steps)&&p.steps.length&&record(p.params??{}),'invalid_preset '+id)
        for(const [name,kind] of Object.entries(p.params??{}))
          requireValue(identifier.test(name)&&Object.hasOwn(kinds,kind),'invalid_parameter '+name)
        if(p.offer!==undefined)requireValue(typeof p.offer?.when?.role==='string'&&p.offer.when.role
          &&typeof p.offer.when.name==='string'&&p.offer.when.name&&record(p.offer.args??{}),'invalid_offer '+id)
        this.#items.set(id,{...p,id})
      }
    }
  }
  list(){
    return [...this.#items.values()].map(({id,description,params={},offer})=>({id,description,params,offer}))
  }
  expand(id,args={}){
    const steps=[],stack=new Set()
    const visit=(key,values)=>{
      const p=this.#items.get(key)
      requireValue(p,'unknown_preset '+key)
      requireValue(!stack.has(key),'recursive_preset '+key)
      stack.add(key)
      const params=p.params??{}
      requireValue(record(values)&&Object.keys(values).every(k=>Object.hasOwn(params,k)),'unexpected_argument '+key)
      for(const [name,kind] of Object.entries(params))
        requireValue(Object.hasOwn(values,name)&&kinds[kind](values[name]),'expected_'+kind+' '+name)
      for(const raw of p.steps){
        const count=substitute(raw?.repeat??1,values)
        requireValue(Number.isSafeInteger(count)&&count>0,'invalid_repeat')
        for(let i=0;i<count;i++){
          if(raw?.op==='call'){
            visit(raw.preset,bind(raw.args??{},values))
            continue
          }
          let step
          if(typeof raw==='string'||Array.isArray(raw)){
            step={op:'hand',commands:typeof raw==='string'?raw:hand(raw,values)}
          }else{
            requireValue(record(raw)&&typeof raw.op==='string','invalid_step '+key)
            const {op,commands,repeat,within,...fields}=raw
            step={op,...bind(fields,values),...(within!==undefined?{within:bind(within,values)}:{}),
              ...(commands!==undefined?{commands}:{})}
          }
          if(step.op==='hand'||step.op==='if')compile(step.commands)
          steps.push(step)
        }
      }
      stack.delete(key)
    }
    visit(id,args)
    const {description,context}=this.#items.get(id)
    return {id,description,context,steps}
  }
}

export async function loadCatalog(extra=process.env.GSH_PRESET_DIR||join(homedir(),'.gsh','presets')){
  const packs=[]
  for(const dir of new Set([resolve(builtins),resolve(extra)])){
    let files
    try{files=await readdir(dir,{withFileTypes:true})}
    catch(e){if(e.code==='ENOENT'&&dir!==resolve(builtins))continue;throw e}
    for(const file of files.filter(f=>f.isFile()&&f.name.endsWith('.gsh.json')).sort((a,b)=>a.name.localeCompare(b.name))){
      const src=await readFile(join(dir,file.name),'utf8')
      try{packs.push(JSON.parse(src.replace(/^\uFEFF/,'')))}
      catch(e){throw Error(file.name+' '+e.message)}
    }
  }
  return new Catalog(packs)
}

if(process.argv[1]&&resolve(process.argv[1])===fileURLToPath(import.meta.url)){
  const [id,raw]=process.argv.slice(2)
  const catalog=await loadCatalog()
  console.log(JSON.stringify(id?catalog.expand(id,JSON.parse(raw??'{}')):catalog.list(),null,2))
}
