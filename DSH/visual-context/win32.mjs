// Each direct share has its own inherited pipes. No address to discover,
// listener to secure or temporary file holding images or pairing credentials.
import {randomUUID} from 'node:crypto'
const channels=new Map()
export function bindWindows(child){
  const key='gsh:stdio:'+randomUUID(), pending=new Map()
  let serial=0,buffer=Buffer.alloc(0),header,payload
  function close(error){
    channels.delete(key)
    for(const job of pending.values())job.finish(error)
  }
  child.once('close',()=>close(Error('source_unavailable')))
  child.stdin.on('error',close)
  child.stdout.on('data',data=>{
    try{
      // Only concatenate header fragments. PNG bytes go directly into the final buffer.
      while(data.length){
        if(!header){
          const nl=data.indexOf(10)
          const line=nl<0?data:data.subarray(0,nl)
          buffer=buffer.length?Buffer.concat([buffer,line]):line
          if(buffer.length>4*1024*1024)throw Error('oversize')
          if(nl<0)return
          header=JSON.parse(buffer)
          data=data.subarray(nl+1)
          buffer=Buffer.alloc(0)
          const n=header.result?.bytes??0
          if(!Number.isSafeInteger(n)||n<0||n>32000000)throw Error('invalid_image')
          payload=Buffer.allocUnsafe(n)
          if(n)header.result.png=payload
        }
        const n=Math.min(payload.length,data.length)
        data.copy(payload,0,0,n)
        payload=payload.subarray(n)
        data=data.subarray(n)
        if(payload.length)return
        const {id,ok,result,error}=header
        const job=pending.get(id)
        if(job?.image&&ok&&(result.encoding!=='png'||result.png?.length<8||result.png?.readUInt32BE(0)!==0x89504e47))
          throw Error('invalid_image')
        job?.finish(ok?null:Error(error),result)
        header=null
      }
    }catch(e){close(e);child.stdin.end()}
  })
  channels.set(key,(params,signal)=>new Promise((resolve,reject)=>{
    signal?.throwIfAborted()
    if(child.stdin.writableEnded||child.exitCode!==null)throw Error('source_unavailable')
    if(pending.size>=32)throw Error('busy')
    const id=++serial
    const line=JSON.stringify({id,params})+'\n'
    if(Buffer.byteLength(line)>65536)throw Error('oversize')
    const abort=()=>finish(signal.reason)
    const timer=setTimeout(()=>finish(Error('timeout')),params.op==='flow'?18000:5000)
    function finish(err,result){
      clearTimeout(timer)
      signal?.removeEventListener('abort',abort)
      pending.delete(id)
      if(err)reject(err);else resolve(result)
    }
    pending.set(id,{finish,image:params.op==='image'})
    signal?.addEventListener('abort',abort,{once:true})
    child.stdin.write(line)
  }))
  return key
}

export async function windowsRpc(key,params,signal){
  const send=channels.get(key)
  if(!send)throw Object.assign(Error('offline'),{code:'ENOENT'})
  return send(params,signal)
}
