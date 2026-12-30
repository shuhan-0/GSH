// Map the 0..1000 image grid through the current crop for all pointer operations.
export function screenSteps(a,frame){
  const {x,y,toX,toY,durationMs,dy,text,key,replace,via}=a
  const point=x!==undefined,drag=toX!==undefined,scroll=dy!==undefined
  if(point!==(y!==undefined)||drag!==(toY!==undefined))throw Error('point_required')
  if(drag&&(!point||scroll||text!==undefined||key||via)||durationMs!==undefined&&!drag)throw Error('invalid_drag')
  if(scroll&&(!dy||text!==undefined||key||via))throw Error('invalid_scroll')
  if(via&&!point)throw Error('invalid_via')
  if(replace&&(!point||text===undefined))throw Error('replace_requires_field_and_text')
  if(text===''&&!replace)throw Error('invalid_text')
  if(key!==undefined){
    const mods=key.toLowerCase().split('+'),code=mods.pop()
    if(!/^(?:[a-z0-9]|enter|return|tab|space|delete|backspace|escape|esc|home|pageup|forwarddelete|end|pagedown|left|right|down|up)$/.test(code)||
       mods.some(m=>!['cmd','opt','ctrl','shift'].includes(m))||new Set(mods).size!==mods.length)throw Error('invalid_key')
  }
  if(!point&&!scroll&&text===undefined&&!key)return []
  function source(x,y){
    if(!Number.isInteger(x)||!Number.isInteger(y)||x<0||x>1000||y<0||y>1000)throw Error('point_outside_image')
    if(!frame)throw Error('refresh_view_first')
    const {pixels:[l,t,w,h],size:[W,H]}=frame
    const axis=(n,size)=>n===1000?size-.5:n*size/1000
    return {x:(l+axis(x,w))/W,y:(t+axis(y,h))/H}
  }
  if(drag)return [{op:'flow',steps:[{op:'down',...source(x,y)},
    {op:'move',...source(toX,toY),ms:durationMs??420},{op:'up'}]}]
  if(scroll)return [{op:'scroll',...source(x??500,y??500),delta:-dy}]
  const steps=[]
  if(point)steps.push({op:'click',...source(x,y),via})
  if(replace)steps.push({op:'key',key:'cmd+a'})
  if(text)steps.push({op:'type',text})
  if(text==='')steps.push({op:'key',key:'backspace'})
  if(key)steps.push({op:'key',key})
  return steps
}
