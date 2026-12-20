// Experimental host-owned read-only checkpoint. No parser or input executor.
// Only a trusted adapter receives requestView. Do not derive calls from text.
export async function runWithView({signal,source,open,refresh,emit,limit=1}){
  if(!Number.isSafeInteger(limit)||limit<0)throw Error('invalid_limit')
  const origin=source()
  const check=()=>{
    signal.throwIfAborted()
    if(!origin||origin!==source())throw Error('source_changed')
  }
  for(let pass=0;;pass++){
    check()
    const local=new AbortController()
    const current=AbortSignal.any([signal,local.signal])
    const cut=new Error('view_requested')
    let active=true,locked=false,finished=false,read=false
    function requestView(){
      if(!active||locked||read||pass>=limit||current.aborted||origin!==source())return false
      read=true
      local.abort(cut)
      return true
    }
    try{
      for await(const chunk of open({signal:current,pass,requestView})){
        check()
        if(read)break
        if(chunk.type==='tool-call-delta'||chunk.block?.type==='tool-call')locked=true
        if(chunk.type==='finish'){finished=true;locked=true}
        // The regular host keeps ownership of all chunks and native tools.
        emit(chunk,pass)
      }
    }catch(e){
      if(!read||(e!==cut&&e.name!=='AbortError'))throw e
    }finally{active=false}
    check()
    if(!read){
      if(!finished)throw Error('truncated_stream')
      return {requests:pass+1,refreshes:pass}
    }
    // Wait for the old iterator's cleanup before sampling. Parent cancellation
    // takes precedence, including when the source changes during refresh.
    await refresh({signal,origin,pass})
    check()
  }
}
