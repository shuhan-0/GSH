import {execFile,spawn} from 'node:child_process'
import {promisify} from 'node:util'
import {join} from 'node:path'
import {existsSync} from 'node:fs'
import {fileURLToPath} from 'node:url'
import {homedir} from 'node:os'
import {compile} from './hand.mjs'

const project=fileURLToPath(new URL('../../',import.meta.url))
const local=fileURLToPath(new URL('.',import.meta.url))
const winHelper='gsh-windows.exe'
const winRoot=process.env.GSH_HOME || (existsSync(join(local,winHelper))?local:existsSync(join(project,winHelper))?project:join(project,'build','windows'))
const root=process.env.GSH_HOME || (existsSync(join(project,'GSH Studio.app'))||existsSync(join(project,'GSH','Sources','main.swift'))?project:join(homedir(),'work','gsh'))
const executable=name=>join(root,name,'Contents','MacOS','GSHInspector')
const standard=executable('GSH Studio.app')
const legacy=executable('GSH Studio 1.1.2.app')
export const helper=process.platform==='win32'?join(winRoot,winHelper):existsSync(standard)||!existsSync(legacy)?standard:legacy
export async function catalog(signal,window){
  const args=['--catalog']
  if(Number.isInteger(window)&&window>0&&window<=0xffffffff)args.push(String(window))
  try{
    const {stdout}=await promisify(execFile)(helper,args,{signal,windowsHide:true,timeout:5000,maxBuffer:4*1024*1024})
    return JSON.parse(stdout)
  }catch(e){signal?.throwIfAborted();throw Error(e.code==='ENOENT'?'helper_unavailable':'catalog_unavailable')}
}
export function matchWindows(windows,{app,window,pid}){
  if(app!==undefined&&(typeof app!=='string'||!app.trim()))throw Error('invalid_app')
  const name=app?.trim().normalize().toLowerCase()
  return windows.filter(w=>(!name||[w.app,w.appName,w.bundleID].some(s=>s?.normalize().toLowerCase()===name))&&
    (window===undefined||window===w.window)&&(pid===undefined||pid===w.pid))
}
export function sourceFor(data,args){
  if(args.display!==undefined){
    if(args.window!==undefined||args.pid!==undefined||args.app!==undefined)throw Error('choose_one_source')
    const d=data.displays.find(d=>args.display==='main'?d.main:String(d.display)===String(args.display))
    if(!d)throw Error('display_unavailable')
    return {display:d.display,spec:'display:'+d.display,label:'整屏 '+d.display}
  }
  const matches=matchWindows(data.windows,args)
  if(!matches.length)throw Error('window_unavailable')
  if(matches.length>1)return {error:'multiple_windows',windows:matches,next:'connect with one window ID'}
  const {window,pid,app}=matches[0]
  return {window,pid,app,spec:'window:'+window+':'+pid,label:app+' 窗口 '+window}
}
export function windowAt({display,windows},view,x,y){
  if(!Number.isFinite(x)||!Number.isFinite(y))throw Error('point_required')
  const [p]=compile('move '+x+' '+y,view)
  const [l,t,w,h]=display
  const X=l+p.x*w,Y=t+p.y*h
  const hit=windows.find(({bounds:[a,b,c,d],onScreen,onDisplay})=>onScreen!==false&&onDisplay!==false&&X>=a&&X<a+c&&Y>=b&&Y<b+d)
  if(!hit)throw Error('no_window_at_point')
  return hit
}

// Shared by the standalone MCP client and DSH. Consent belongs to the host.
export async function launchNative(token,signal,source,start=spawn){
  signal.throwIfAborted()
  const windows=process.platform==='win32'&&start===spawn
  if(windows&&!source)throw Error('picker_unavailable')
  const env=windows?{SystemRoot:process.env.SystemRoot,TEMP:process.env.TEMP,TMP:process.env.TMP}:{HOME:homedir(),PATH:'/usr/bin:/bin'}
  const child=start(helper,source?['--dsh-share','--isolated','--source='+source.spec]:['--dsh-share'],{stdio:['pipe','pipe',process.env.GSH_DEBUG==='1'?'inherit':'ignore'],windowsHide:true,env})

  child.stdin.on("error",()=>{})
  try{
    await new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>finish(Error("selection_timeout")),61000)
      const abort=()=>finish(Error("cancelled"))
      const fail=()=>finish(Error('helper_unavailable'))
      const exit=()=>finish(Error('window_selection_cancelled'))
      signal.addEventListener('abort',abort,{once:true})
      function finish(err){
        clearTimeout(timer)
        child.off('error',fail)
        child.off('exit',exit)
        child.stdout.off('data',ready)
        signal.removeEventListener('abort',abort)
        if(err)reject(err);else resolve()
      }
      child.once('error',fail)
      child.once('exit',exit)
      let output=''
      function ready(b){
        output+=b
        if(output.includes("\n"))finish(output.startsWith("READY ")?null:Error(output.startsWith("ERROR ")?output.slice(6).trim():"helper_failed"))
      }
      child.stdout.on("data",ready)
      child.stdin.write(token+"\n")
    })
    if(windows)child.gshPath=(await import('./win32.mjs')).bindWindows(child)
    return child
  }catch(e){child.stdin.end();throw e}
}
