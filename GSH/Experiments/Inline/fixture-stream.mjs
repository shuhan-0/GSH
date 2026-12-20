// NEGATIVE CONTROL. Only synthetic input and disposable test pages.
// Quoted commands with a current tag WILL execute in this fixture.
// Research only. No OS dispatch, no interception of DSH tool calls.
import {randomBytes} from 'node:crypto'
import {compile} from '../../../DSH/visual-context/hand.mjs'

export function ticket(){return randomBytes(4).toString('hex')}
const fail=reason=>{throw Error(reason)}
export function decode(body,view){
  const commands=[]
  let rest=body
  while(rest){
    const m=/^(?:T("(?:[^"\\\x00-\x1F]|\\.)*")|([CMSDKW])([^\s]+))(?: +|$)/u.exec(rest)
    if(!m)fail('syntax')
    const [,literal,op,value]=m
    if(literal)commands.push('type '+literal)
    else if(op==='K'){
      if(!/^[a-zA-Z0-9+_-]+$/.test(value))fail('key')
      commands.push('key '+value)
    }else{
      if(!/^-?\d+(?:,-?\d+)*$/.test(value))fail('number')
      commands.push(({C:'click',M:'move',S:'scroll',D:'drag',W:'wait'})[op]+' '+value.replaceAll(',',' '))
    }
    rest=rest.slice(m[0].length)
  }
  return compile(commands.join('\n'),view)
}

// One instance per fresh assistant stream. Host owns logical step, destination,
// authority, execution log and cancellation. Default is measurement only.
export function fixtureStream({tag=ticket(),view=null,signal,executor,mode='shadow',ledger=new Set(),step}={}){
  if(!/^[0-9a-f]{8}$/.test(tag)||!['shadow','settled','early'].includes(mode))fail('config')
  if(mode!=='shadow'&&(!executor||!step||!signal))fail('host_required')
  const log=[],pending=[],abort=new AbortController()
  const active=signal?AbortSignal.any([signal,abort.signal]):abort.signal
  const prefix='@'+tag
  let index=null,buffer='',fence='',stop=false,reason,finished=false,closed=false
  let running=Promise.resolve(),claimed=false
  function cancel(error){
    reason??=error
    abort.abort()
    for(const row of log)if(['queued','prepared'].includes(row.status))row.status='cancelled'
  }
  function submit(row,steps){
    if(!claimed){
      if(ledger.has(step))return cancel('replay')
      ledger.add(step)
      claimed=true
    }
    row.status='queued'
    running=running.then(async()=>{
      for(const op of steps){
        if(active.aborted)return cancel('aborted')
        row.status='running'
        row.started??=performance.now()
        const result=await executor(op,active)
        if(result?.dispatched!==true||result.stopped)fail('unconfirmed')
        row.done++
      }
      row.status='sent'
      row.ended=performance.now()
    }).catch(()=>{row.status='unknown';cancel('execution_failed')})
  }
  function line(s){
    if(reason||stop)return
    if(fence){
      const close=s.trim()
      if(close.length>=fence.length&&[...close].every(c=>c===fence[0]))fence=''
      return
    }
    const f=/^\s*(`{3,}|~{3,})/.exec(s)
    if(f){fence=f[1];return}
    if(!s.startsWith(prefix))return
    const pace=s[prefix.length]
    if(!['+','.','?'].includes(pace)||s[prefix.length+1]!==' ')return cancel('header')
    let steps
    try{steps=decode(s.slice(prefix.length+2),view)}catch{return cancel('invalid_line')}
    const row={pace,count:steps.length,done:0,ready:performance.now(),status:'prepared'}
    log.push(row)
    if(pace==='?')stop=true
    if(mode==='shadow'){row.status='shadow';return}
    // Never reorder an early line ahead of an earlier deferred one.
    if(mode==='early'&&pace==='+'&&!pending.length)submit(row,steps)
    else pending.push([row,steps])
  }
  function push(c){
    if(closed||reason)return
    if(active.aborted)return cancel('aborted')
    if(c.type==='tool-call-delta'||c.block?.type==='tool-call')return cancel('native_tool')
    if(c.type==='finish'){
      if(finished||c.reason?.kind!=='stop')return cancel('unfinished')
      finished=true
      return
    }
    if(c.type==='block-end'&&c.index===index){buffer='';index=null;return}
    if(c.type!=='text-delta')return
    if(finished||!Number.isInteger(c.index)||typeof c.text!=='string')return cancel('stream')
    if(index!==c.index){buffer='';index=c.index}
    const lines=(buffer+c.text).split('\n')
    buffer=lines.pop()
    for(const s of lines)line(s.replace(/\r$/,''))
  }
  async function end(){
    if(!closed){
      closed=true
      if(!finished||active.aborted)cancel('unfinished')
      if(!reason)for(const [r,s] of pending)submit(r,s)
    }
    await running
    if(active.aborted)reason??='aborted'
    return {log,reason,observe:stop&&!reason}
  }
  return {tag,push,end,cancel,log}
}
