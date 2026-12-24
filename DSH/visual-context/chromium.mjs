// A private pipe and a new temporary profile per process. Never attach to an
// existing profile or listen on a debugging port.
import {spawn} from 'node:child_process'
import {mkdtemp,rm} from 'node:fs/promises'
import {existsSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {dirname,join,resolve} from 'node:path'

function executable(){
  if(process.env.GSH_BROWSER)return process.env.GSH_BROWSER
  if(process.platform!=='win32')return '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
  const roots=[process.env.ProgramFiles,process.env['ProgramFiles(x86)'],process.env.LOCALAPPDATA].filter(Boolean)
  for(const path of ['Google/Chrome/Application/chrome.exe','Microsoft/Edge/Application/msedge.exe']){
    for(const root of roots)if(existsSync(join(root,path)))return join(root,path)
  }
  throw Error('browser_unavailable')
}
export async function startChromium({windowed=false,onDocumentReady}={}){
  const chrome=executable()
  const parent=resolve(tmpdir())
  const dir=await mkdtemp(join(parent,'gsh-page-'))
  const mode=windowed?['--disable-features=CalculateNativeWinOcclusion,Translate']:
    ['--headless=new','--disable-background-timer-throttling','--disable-renderer-backgrounding']
  const child=spawn(chrome,[...mode,'--remote-debugging-pipe','--user-data-dir='+dir,
    '--no-first-run','--no-default-browser-check','--disable-background-networking',
    '--disable-sync','--disable-extensions','--no-startup-window'],
    {windowsHide:true,stdio:['ignore','ignore','ignore','pipe','pipe'],
      ...(windowed?{env:{...process.env,TEMP:dir,TMP:dir}}:{})})
  const pending=new Map()
  let id=0,buffer='',closed=false,closing
  let resolveExit
  const exited=new Promise(resolve=>{resolveExit=resolve})
  function fail(){
    closed=true
    for(const f of pending.values())f({error:{message:'browser_closed'}})
    pending.clear()
  }
  child.once('error',fail)
  child.once('close',()=>{fail();resolveExit()})
  const [, , ,send,receive]=child.stdio
  if(!send||!receive){
    await exited
    if(dirname(dir)===parent)await rm(dir,{recursive:true,force:true,maxRetries:3})
    throw Error('browser_unavailable')
  }
  send.on('error',fail);receive.on('error',fail)
  receive.setEncoding('utf8')
  receive.on('data',data=>{
    const pieces=(buffer+data).split('\0')
    buffer=pieces.pop()
    for(const piece of pieces){
      const msg=JSON.parse(piece)
      if(msg.id)pending.get(msg.id)?.(msg)
      else if(msg.method==='Page.domContentEventFired')onDocumentReady?.(msg.sessionId)
    }
  })
  function call(method,params={},sessionId){
    if(closed)return Promise.reject(Error('browser_closed'))
    const n=++id
    return new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{pending.delete(n);reject(Error('timeout'))},15000)
      pending.set(n,r=>{
        clearTimeout(timer);pending.delete(n)
        if(r.error)reject(Error(method+' '+r.error.message))
        else resolve(r.result)
      })
      send.write(JSON.stringify({id:n,method,params,sessionId})+'\0')
    })
  }
  function close(){
    return closing??=shutdown()
  }
  async function shutdown(){
    if(!closed)void call('Browser.close').catch(()=>{})
    const kill=setTimeout(()=>child.kill(),3000)
    await exited
    clearTimeout(kill)
    if(dirname(dir)===parent)await rm(dir,{recursive:true,force:true,maxRetries:5})
  }
  return {call,close,pid:child.pid,get closed(){return closed}}
}

// A native GSH screenshot includes the browser frame. UI Automation supplies
// the page rectangle in physical window pixels. Chromium receives CSS pixels.
export function pagePoint({x,y},[width,height],bounds,viewport){
  if(!bounds||!viewport)throw Error('document_unavailable')
  const [left,top,w,h]=bounds
  const {clientWidth:vw,clientHeight:vh}=viewport
  if(![x,y,width,height,left,top,w,h,vw,vh].every(Number.isFinite)||Math.min(w,h,vw,vh,width,height)<=0)
    throw Error('invalid_page_geometry')
  const px=x*width-left,py=y*height-top
  if(px<0||py<0||px>=w||py>=h)throw Error('outside_webpage')
  // A vertical or horizontal scrollbar may take up space on one axis.
  const scale=Math.max(vw/w,vh/h)
  if(Math.abs(vw/w-vh/h)>scale*0.08)throw Error('page_geometry_changed')
  return {x:px*scale,y:py*scale}
}

// Only used with a private, newly created page target. No DOM selectors,
// navigation, global input or implicit retries on unconfirmed dispatch.
export async function pageInput(send,q,point){
  if(q.op==='click'){
    const p={...point,button:'left',clickCount:1}
    await send('Input.dispatchMouseEvent',{...p,type:'mousePressed',buttons:1})
    await send('Input.dispatchMouseEvent',{...p,type:'mouseReleased',buttons:0})
  }else if(q.op==='move'){
    await send('Input.dispatchMouseEvent',{...point,type:'mouseMoved'})
  }else if(q.op==='scroll'){
    await send('Input.dispatchMouseEvent',{...point,type:'mouseWheel',deltaX:0,deltaY:-q.delta})
  }else if(q.op==='type'){
    if(!q.text)throw Error('invalid_text')
    await send('Input.insertText',{text:q.text})
  }else if(q.op==='key'){
    if(['back','forward','alt+left','alt+right'].includes(q.key)){
      const {entries,currentIndex}=await send('Page.getNavigationHistory',{})
      const offset=q.key==='back'||q.key==='alt+left'?-1:1
      const entry=entries[currentIndex+offset]
      if(!entry||!/^https?:\/\//i.test(entry.url))throw Error('no_page_history')
      await send('Page.navigateToHistoryEntry',{entryId:entry.id})
      return {result:'dispatched',via:'page'}
    }
    const named={Enter:13,Escape:27,Tab:9,Backspace:8,Delete:46,Home:36,End:35,PageUp:33,PageDown:34,
      ArrowLeft:37,ArrowUp:38,ArrowRight:39,ArrowDown:40,Space:32}
    const name=q.key.toLowerCase()
    const all=name==='ctrl+a'
    const control=all||name==='ctrl+home'||name==='ctrl+end'
    const single=control?name.slice(5):name
    const letter=/^[a-z0-9]$/.test(single)
    const code=letter?(/^[0-9]$/.test(single)?'Digit':'Key')+single.toUpperCase():
      Object.keys(named).find(k=>[k.toLowerCase(),k.toLowerCase().replace(/^arrow/,'')].includes(single))
    if(!code)throw Error('unsupported_page_key')
    const props={code,key:letter?single:code==='Space'?' ':code,windowsVirtualKeyCode:letter?single.toUpperCase().charCodeAt(0):named[code],modifiers:control?2:0}
    const text=letter&&!control?single:code==='Enter'?'\r':code==='Space'?' ':undefined
    await send('Input.dispatchKeyEvent',{...props,type:text?'keyDown':'rawKeyDown',text,commands:all?['selectAll']:undefined})
    await send('Input.dispatchKeyEvent',{...props,type:'keyUp'})
  }else throw Error('unsupported_page_input')
  return {result:'dispatched',via:'page'}
}
