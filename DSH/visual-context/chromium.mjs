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
