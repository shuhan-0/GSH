// Public, host-independent client. Only the transport and image/hand libraries
// are shared with the DSH plugin. No host, model, account or API key is needed.
import {randomUUID} from 'node:crypto'
import {execFileSync} from 'node:child_process'
import {join} from 'node:path'
import {homedir} from 'node:os'
import {readFile} from 'node:fs/promises'
import {setTimeout as sleep} from 'node:timers/promises'
import {startChromium} from '../DSH/visual-context/chromium.mjs'
import {catalog,matchWindows,sourceFor,launchNative,windowAt} from '../DSH/visual-context/discovery.mjs'
import {bindTail,rpc} from '../DSH/visual-context/tail.mjs'
import {runHand} from '../DSH/visual-context/hand.mjs'
import {Program} from '../DSH/visual-context/program.mjs'
import {loadCatalog,formOptions} from './presets.mjs'

const fail=error=>{throw Error(error)}
const windows=process.platform==='win32'
const store={saveImage:async({data})=>data}
const local={provider:'local',model:'GSH',sessionId:'local'}
const state=(c,signal)=>c.read({op:'visual-check',token:c.token},signal)
function close(c){
  if(!c)return
  c.program.clear()
  c.binding.close()
  c.abort.abort()
  c.child.stdin.end()
  return c.browser?.close()
}

// Ordinary _blank links can activate the browser even when UIA dispatch
// never requests focus. This is a startup option for disposable profiles
// only. The isolated world neither reads page text nor dispatches clicks.
const sameTabLinks=`(() => {
  const update = a => {
    if (a instanceof HTMLAnchorElement && a.target.toLowerCase() === '_blank' &&
        !a.hasAttribute('download') && ['http:', 'https:'].includes(a.protocol)) a.target = '_self'
  }
  new MutationObserver(records => {
    for (const r of records) {
      if (r.type === 'attributes') update(r.target)
      else for (const node of r.addedNodes) {
        if (node.nodeType !== 1) continue
        update(node)
        for (const link of node.querySelectorAll('a[target]')) update(link)
      }
    }
  }).observe(document,{subtree:true,childList:true,attributes:true,attributeFilter:['target','href']})
})()`

// The private pipe configures the disposable OS window. All observations
// and inputs still use the same single-window GSH backend as connect.
async function browserSource(args,signal,allowDownloads,sameTab){
  if(process.platform!=='win32')fail('windows_required')
  if(Object.keys(args).some(k=>!['action','url','ms'].includes(k)))fail('choose_one_source')
  if(args.ms!==undefined&&(!Number.isSafeInteger(args.ms)||args.ms<1||args.ms>60000))fail('invalid_wait')
  if(typeof args.url!=='string'||!URL.canParse(args.url))fail('http_url_required')
  const url=new URL(args.url)
  if(!['http:','https:'].includes(url.protocol)||url.username||url.password)fail('http_url_required')
  let navigating,ready=false
  const browser=await startChromium({windowed:true,onDocumentReady:id=>{
    if(id&&id===navigating)ready=true
  }})
  try{
    signal.throwIfAborted()
    if(!browser.pid)fail('browser_unavailable')
    if(!allowDownloads)await browser.call('Browser.setDownloadBehavior',{behavior:'deny'})
    const {targetId}=await browser.call('Target.createTarget',{url:sameTab?'about:blank':url.href,
      newWindow:true,background:true,focus:false,width:1100,height:800})
    // With a disposable single tab, bind the blank window first. This lets
    // the native background-window path lower and check it before any site
    // code runs or a slow navigation can hold up connection.
    const navigate=sameTab?async()=>{
      const {sessionId}=await browser.call('Target.attachToTarget',{targetId,flatten:true})
      await browser.call('Page.enable',{},sessionId)
      await browser.call('Page.addScriptToEvaluateOnNewDocument',{worldName:'GSH single window',source:sameTabLinks},sessionId)
      navigating=sessionId
      const result=await browser.call('Page.navigate',{url:url.href},sessionId).catch(e=>{
        if(e.message==='timeout')fail('browser_navigation_timeout')
        throw e
      })
      if(result.errorText)fail('browser_navigation_failed '+result.errorText)
      // Early accessibility data can consist of just the header or the
      // no-script fallback. This event carries no page content.
      const until=performance.now()+Math.min(args.ms??5000,2500)
      while(!ready&&!browser.closed&&performance.now()<until)await sleep(40,undefined,{signal})
    }:undefined
    const until=performance.now()+5000
    do{
      if(browser.closed)fail('browser_closed')
      const data=await catalog(signal)
      const windows=matchWindows(data.windows,{pid:browser.pid})
      if(windows.length>1)fail('multiple_browser_windows')
      if(windows.length===1)return {source:sourceFor(data,{pid:browser.pid,window:windows[0].window}),browser,navigate}
      await sleep(100,undefined,{signal})
    }while(performance.now()<until)
    fail('browser_window_timeout')
  }catch(e){await browser.close();throw e}
}

async function open(source,signal,background=false){
  const token=randomUUID()
  const launch=background?{...source,spec:'background-'+source.spec}:source
  const child=await launchNative(token,signal,launch)
  try{
    const path=child.gshPath??join(execFileSync('/usr/bin/getconf',['DARWIN_USER_TEMP_DIR'],{encoding:'utf8'}).trim(),'gsh-studio','shell-'+child.pid+'.sock')
    const {session,features,active,desktop}=await rpc(path,{op:'status'},signal)
    if(!active||!session||!features?.includes('pair.v1')||!!desktop!==(source.display!==undefined))fail('source_mismatch')
    const read=(q,s)=>rpc(path,{...q,session},s)
    const pair=await read({op:'visual-pair',token,label:'GSH local tools'},signal)
    if(!pair.granted||(!desktop&&pair.window!==source.window))fail('pair_mismatch')
    const {client}=await read({op:'visual-check',token},signal)
    const control=client&&await read({op:'request',client,scope:'background'},signal)
    const binding=bindTail({...local,agentSession:local.sessionId,path,session,store,limit:null,maxHz:60})
    binding.sketch.exportDir=join(homedir(),'.gsh','exports')
    const backgroundOnly=windows&&!desktop&&(background||control?.foreground!==true)
    return {path,session,token,child,source,read,binding,client,desktop,control:!!control?.granted,backgroundOnly,
      abort:new AbortController(),program:new Program()}
  }catch(e){child.stdin.end();throw e}
}

async function sample(c,signal,refresh=false){
  if(refresh)c.binding.refresh()
  const {limited}=c.binding.stats
  const frame=await c.binding.sample({...local,signal})
  if(!frame)return {imageID:c.binding.raw()?.imageID,...(limited===c.binding.stats.limited?{unchanged:true}:{limited:true})}
  frame.begin()
  frame.commit()
  c.needsView=false
  const {imageID,size,pixels,imageSize,attachment:png,contextImage:overview}=frame
  return {imageID,size,pixels,imageSize,png,overview}
}

async function hand(c,commands,after,signal){
  if(c.needsView)fail('refresh_view_first')
  const current=await state(c,signal)
  if(!current.granted||!c.control)fail('control_required')
  if(current.suspended)fail('suspended')
  const view=c.binding.raw()
  if(!view||current.captureEpoch!==view.captureEpoch)fail('refresh_view_first')
  const call=async body=>{
    const q={...body,client:c.client,captureEpoch:current.captureEpoch}
    if(windows&&body.op==='click'&&!body.via)q.via='background'
    if(c.backgroundOnly)q.backgroundOnly=true
    if(body.op==='unsubscribe')return c.read(q)
    if(body.op!=='flow')return c.read(q,signal)
    const stop=()=>void c.read({op:'flow-stop',action_id:q.action_id,client:c.client}).catch(()=>{})
    signal.addEventListener('abort',stop,{once:true})
    try{return await c.read(q,signal)}finally{signal.removeEventListener('abort',stop)}
  }
  return runHand(c,commands,signal,call,after)
}

async function wait(c,args,signal,onChange){
  const ms=args.ms??3000
  if(!Number.isInteger(ms)||ms<1||ms>60000)fail('invalid_wait')
  const {subscription}=await c.read({op:'subscribe',ttl:Math.ceil(ms/1000)+2,rect:args.region??c.binding.status().rect??undefined,
    policy:'events',minDelta:args.minDelta??1,hz:12},signal)
  const until=performance.now()+ms
  let cursor=0
  try{
    if(onChange&&await onChange())return {event:'trigger'}
    while(performance.now()<until){
      const waitMs=Math.min(2500,Math.max(1,Math.ceil(until-performance.now())))
      const batch=await c.read({op:'next',subscription,since:cursor,waitMs},signal)
      if(batch.gap)fail('gap')
      if(batch.cursor===cursor)continue
      cursor=batch.cursor
      if(!onChange)return {event:'change',cursor}
      if(await onChange())return {event:'trigger',cursor}
    }
    return {event:'timeout'}
  }finally{await c.read({op:'unsubscribe',subscription}).catch(()=>{})}
}

// UI Automation can return before the compositor presents a change. Subscribe
// before dispatch so a fast repaint isn't missed. Never repeat the action.
async function controlAction(c,op,target,text,signal){
  if(!target)fail('ref_required')
  const selector=op==='reveal'?{role:target.role,name:target.name}:{ref:target}
  if(op==='set'&&typeof text!=='string')fail('text_required')
  const actionID=randomUUID()
  const rect=c.binding.status().rect??undefined
  const {subscription}=await c.read({op:'subscribe',policy:'events',rect,ttl:6},signal)
  try{
    const response=await c.read({op,...selector,text,action_id:actionID,client:c.client,
      ...(c.backgroundOnly?{backgroundOnly:true}:{})},signal)
    if(!['verified','dispatched'].includes(response.result))fail(response.result??'unknown')
    const batch=await c.read({op:'next',subscription,since:0,waitMs:180},signal).catch(()=>null)
    const observation=!batch?'unavailable':batch.cursor>0?'pixels_changed':'timeout'
    return {ok:true,result:response.result,actionID,observation}
  }catch(e){return {ok:false,error:e.message,actionID}}
  finally{await c.read({op:'unsubscribe',subscription}).catch(()=>{})}
}

async function program(c,args,signal){
  async function act(op,item,text,s){
    if(op!=='reveal'&&!item.ref)fail(item.enabled===false?'element_disabled':'element_not_actionable')
    const result=await controlAction(c,op,op==='reveal'?item:item.ref,text,s)
    if(!result.ok)throw Object.assign(Error(result.error),{partial:result})
    return result
  }
  const io={
    checkbox:windows,
    editableCombo:windows,
    needsView:c.needsView,
    async elements(s){
      const scan=c.document?await elements(c,{document:true},s):await c.read({op:'ax'},s)
      if(!scan.complete)fail('incomplete_ax')
      return scan.items
    },
    press:(item,s)=>act('press',item,undefined,s),
    set:(item,text,s)=>act('set',item,text,s),
    ...(windows?{
      reveal:(step,s)=>act('reveal',step,undefined,s),
      center:(item,s)=>act('center',item,undefined,s)
    }:{}),
    async hand(commands,s){
      const result=await hand(c,commands,undefined,s)
      if(!result.ok)throw Object.assign(Error(result.error),{partial:result})
    }
  }
  if(args.op==='press'||args.op==='set'){
    return controlAction(c,args.op,args.ref,args.text,signal)
  }
  if(args.op==='clear'){c.program.clear();c.program=new Program();return {ok:true}}
  if(args.op==='watch'){
    if(!c.program.hasTriggers())fail('no_active_trigger')
    const event=await wait(c,args,signal,()=>c.program.checkpoint(io,signal))
    return {ok:true,...event,presets:c.program.list()}
  }
  if(args.duringStream)fail('use_watch_for_mcp')
  return c.program.execute(args,io,signal)
}

// Filter only the reply, never the tree used to resolve a unique action.
async function elements(c,args,signal){
  if(!windows||!args.document)return c.read({op:'ax'},signal)
  const ms=args.ms??2500
  if(!Number.isSafeInteger(ms)||ms<1||ms>60000)fail('invalid_wait')
  const until=performance.now()+ms
  // During navigation the old Document dies before its replacement is
  // exposed. Retry only the read, never the input that caused navigation.
  for(;;){
    try{return await c.read({op:'ax',document:true},signal)}
    catch(e){
      if(e.message!=='document_unavailable'||performance.now()>=until)throw e
      await sleep(85,undefined,{signal})
    }
  }
}
async function controls(c,filter,signal,scan){
  const {role,contains,limit=24}=filter??{}
  const {items,complete,keyboardReady}=scan??await c.read({op:'ax'},signal)
  const matches=items.filter(x=>(!role||x.role===role)
    &&(!contains||x.name?.includes(contains))
    &&(role||contains||x.role==='AXDocument'||(x.ref&&x.role!=='AXRow')))
  const compact=matches.slice(0,limit).map(({role,name,ref,checked,selected,enabled})=>
    ({role,name,ref,checked,selected,...(enabled===false?{enabled}:{})}))
  return {items:compact,complete,...(keyboardReady!==undefined?{keyboardReady}:{}),
    matched:matches.length,omitted:matches.length-compact.length}
}

export class GSH {
  #current
  #busy=false
  #timer
  #display
  #downloads
  #sameTab
  constructor({allowDisplay=false,allowDownloads=true,sameTab=false}={}){
    this.#display=allowDisplay
    this.#downloads=allowDownloads
    this.#sameTab=sameTab
  }
  close(){
    clearTimeout(this.#timer)
    const ending=close(this.#current)
    this.#current=undefined
    return ending?.catch(()=>({cleanupError:'temporary_profile_cleanup_failed'}))
  }
  async call(tool,args={},signal=new AbortController().signal){
    signal.throwIfAborted()
    if(this.#busy)fail('busy')
    this.#busy=true
    clearTimeout(this.#timer)
    try{
      const {feedback,filter,...input}=args
      if(input.here!==undefined&&(tool!=='gsh'||input.op!=='library'||input.preset!==undefined))fail('here_requires_library')
      if(tool==='gsh'&&(input.op==='library'||input.preset!==undefined||input.args!==undefined)){
        if(!['library','run','save'].includes(input.op)||input.steps!==undefined||
          input.op==='run'&&input.name!==undefined)fail('choose_preset_or_steps')
        const catalog=await loadCatalog()
        if(input.op==='library'&&!input.preset){
          if(input.args!==undefined)fail('preset_required')
          if(!input.here)return {ok:true,presets:catalog.list()}
          const c=this.#current
          if(!c)fail('connect_first')
          const scan=await elements(c,{document:c.document},signal)
          if(!scan.complete)fail('incomplete_ax')
          return {ok:true,presets:catalog.list(),forms:formOptions(scan.items)}
        }
        const plan=catalog.expand(input.preset,input.args)
        if(input.op==='library')return {ok:true,...plan}
        input.steps=plan.steps
        delete input.args
        delete input.preset
      }
      const listing=tool==='vision'&&input.action==='elements'
      if(input.document!==undefined&&(!windows||!listing))fail('document_requires_elements')
      const connection=tool==='vision'&&['browser','connect'].includes(input.action)
      const action=tool==='hand'||(tool==='gsh'&&['press','set','run','watch'].includes(input.op))
      if(feedback!==undefined&&(!(connection||action)||!['image','controls','both'].includes(feedback)))fail('invalid_feedback')
      if(filter!==undefined){
        if(!listing&&!['controls','both'].includes(feedback))fail('controls_feedback_required')
        if(!filter||typeof filter!=='object'||Array.isArray(filter)
            ||Object.keys(filter).some(k=>!['role','contains','limit'].includes(k))
            ||['role','contains'].some(k=>filter[k]!==undefined&&(typeof filter[k]!=='string'||!filter[k]))
            ||filter.limit!==undefined&&(!Number.isSafeInteger(filter.limit)||filter.limit<1||filter.limit>100))fail('invalid_filter')
        if(listing){
          if(!this.#current)fail('connect_first')
          return await controls(this.#current,filter,signal,await elements(this.#current,input,signal))
        }
      }
      const firstControls=connection&&feedback==='controls'?(filter??{}):undefined
      const result=await this.#call(tool,input,signal,firstControls)
      const c=this.#current
      if(!action&&!(connection&&result.connected))return result
      if(!c)return {...result,viewError:'disconnected'}
      // Feedback failures do not change the action outcome. Never replay.
      if(feedback==='controls'){
        c.needsView=true
        if(connection)return result
      }else if(action){
        c.needsView=true
        try{Object.assign(result,await sample(c,signal,true))}
        catch(e){result.viewError=e.message}
      }
      if(feedback==='controls'||feedback==='both'){
        try{Object.assign(result,await controls(c,filter,signal))}
        catch(e){result.controlsError=e.message}
      }
      return result
    }
    finally{
      this.#busy=false
      if(this.#current)this.#timer=setTimeout(()=>this.close(),900000).unref()
    }
  }
  async #connect(source,signal,{browser,navigate,ms=5000,firstControls}){
    const next=await open(source,signal,!!browser)
    try{
      let contentDetected=false,scan
      if(browser){
        if(navigate){
          if((await next.read({op:'status'},signal)).foreground!==false)fail('target_foreground')
          await navigate()
          if((await next.read({op:'status'},signal)).foreground!==false)fail('target_foreground')
        }
        // First paint may only have the browser frame. Let accessibility
        // initialize, but still return a view when a site is slow to respond.
        const until=performance.now()+ms
        do{
          scan=await next.read({op:'ax'},signal).catch(()=>null)
          signal.throwIfAborted()
          if(!scan)break
          const doc=scan.items.findIndex(i=>i.role==='AXDocument')
          if(doc>=0&&scan.items.slice(doc+1).some(i=>i.name&&i.bounds[1]>=scan.items[doc].bounds[1]
              &&['AXLink','AXStaticText','AXTextField','AXComboBox','AXImage'].includes(i.role))){
            // The accessibility tree can arrive slightly before presentation.
            contentDetected=true
            if(!firstControls)await sleep(80,undefined,{signal})
            break
          }
          await sleep(120,undefined,{signal})
        }while(performance.now()<until)
      }
      // Keep the old connection until the first requested observation works.
      const frame=firstControls?await controls(next,firstControls,signal,scan):await sample(next,signal)
      signal.throwIfAborted()
      if((!firstControls&&!frame.png)||next.child.exitCode!==null)fail('first_frame_timeout')
      const current=this.#current
      if(current?.browser&&current.source.pid===source.pid){
        browser=current.browser
        current.browser=undefined
      }
      this.close()
      next.browser=browser
      next.document=!!(windows&&browser&&this.#sameTab)
      this.#current=next
      next.child.once('exit',()=>{if(this.#current===next)this.close()})
      return {connected:true,source:source.label,control:next.control?'background':'unavailable',
        ...(browser?{contentDetected}:{}),
        ...(windows?{backgroundOnly:next.backgroundOnly}:{}),...frame}
    }catch(e){close(next);throw e}
  }
  async #call(tool,args,signal,firstControls){
    const op=tool==='vision'?args.action:tool
    const c=this.#current
    if(op==='disconnect')return {connected:false,...await this.close()}
    if(op==='browser'){
      const {source,browser,navigate}=await browserSource(args,signal,this.#downloads,this.#sameTab)
      try{
        const result=await this.#connect(source,signal,{browser,navigate,ms:args.ms,firstControls})
        return {...result,pid:source.pid,window:source.window,temporary:true}
      }catch(e){await browser.close();throw e}
    }
    if(op==='windows'){
      const data=c?.desktop?await c.read({op:'windows',catalog:true},signal):await catalog(signal)
      return {...data,windows:matchWindows(data.windows,args)}
    }
    if(op==='connect'){
      if(args.display!==undefined&&!this.#display)fail('display_consent_required')
      if([args.app,args.pid,args.window,args.display].every(x=>x===undefined))fail('source_required')
      const source=sourceFor(await catalog(signal,args.window),args)
      if(source.error)return source
      if(c?.source.spec===source.spec)return {connected:true,source:source.label,
        ...(windows?{backgroundOnly:c.backgroundOnly}:{}),
        ...await (firstControls?controls(c,firstControls,signal):sample(c,signal,true))}
      return this.#connect(source,signal,{firstControls})
    }
    if(op==='status'){
      if(!c)return {connected:false}
      const info=await c.read({op:'status'},signal)
      return {connected:true,source:c.source.label,control:c.control,suspended:info.suspended,
        ...(windows?{backgroundOnly:c.backgroundOnly,foreground:info.foreground}:{}),
        size:info.size,captureEpoch:info.captureEpoch,vision:info.vision,...c.binding.status()}
    }
    if(!c)fail('connect_first')
    signal=AbortSignal.any([signal,c.abort.signal])
    if(op==='elements')return elements(c,args,signal)
    if(op==='receipt')return c.read({op:'receipt',action_id:args.actionID},signal)
    if(op==='control'){
      if(!c.desktop)fail('display_required')
      let window=args.window
      if(args.x!==undefined||args.y!==undefined){
        if(window!==undefined)fail('choose_point_or_window')
        window=windowAt(await c.read({op:'windows'},signal),c.binding.view(),args.x,args.y).window
      }
      const r=await c.read({op:'request',client:c.client,window,scope:'background'},signal)
      if(!r.granted)fail('control_required')
      c.control=true
      c.program.clear();c.program=new Program()
      c.binding.crop(null)
      return {window:r.window,autoTarget:r.autoTarget,...await sample(c,signal,true)}
    }
    if(op==='view'){
      if(args.level!==undefined)c.binding.level(args.level)
      if(args.rect!==undefined)c.binding.crop(args.rect,args.overview)
      if(args.full)c.binding.crop(null)
      return sample(c,signal,c.needsView||!args.changedOnly)
    }
    if(op==='sketch'){
      const frame=c.binding.raw()
      if(!frame||c.needsView)fail('refresh_view_first')
      const result=await c.binding.sketch.edit(args.commands,frame,await state(c,signal),signal,c.abort.signal)
      if(result.path)return {...result,png:await readFile(result.path)}
      return {...result,...await sample(c,signal,true)}
    }
    if(op==='wait'){
      const event=await wait(c,args,signal)
      return {...event,...(event.event==='change'?await sample(c,signal,true):{})}
    }
    if(op!=='hand'&&op!=='gsh')fail('invalid_action')
    if(args.imageID!==undefined&&(c.needsView||args.imageID!==c.binding.raw()?.imageID))fail('stale_image')
    if(op==='hand'){
      const after=args.after??(/(?:^|\n)\s*(?:full|zoom\b)/.test(args.commands)?undefined:'same')
      return hand(c,args.commands,after,signal)
    }
    return program(c,args,signal)
  }
}
