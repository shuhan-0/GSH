// Swift can map individual PNG points directly. Motion flows instead take
// normalized window coordinates, so convert both endpoints through the crop.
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
  if(!frame?.imageID)throw Error('refresh_view_first')
  const {imageID,imageSize:[width,height],pixels:[l,t,w,h],size:[W,H]}=frame
  function pixel(x,y){
    if(!Number.isInteger(x)||!Number.isInteger(y)||x<0||x>=width||y<0||y>=height)throw Error('point_outside_image')
    return {imageID,x,y}
  }
  function source(x,y){
    pixel(x,y)
    return {x:(l+(x+.5)*w/width)/W,y:(t+(y+.5)*h/height)/H}
  }
  if(drag)return [{op:'flow',steps:[{op:'down',...source(x,y)},
    {op:'move',...source(toX,toY),ms:durationMs??420},{op:'up'}]}]
  if(scroll)return [{op:'scroll',...pixel(x??Math.floor(width/2),y??Math.floor(height/2)),delta:-dy}]
  const steps=[]
  if(point)steps.push({op:'click',...pixel(x,y),via})
  if(replace)steps.push({op:'key',key:'cmd+a'})
  if(text)steps.push({op:'type',text})
  if(text==='')steps.push({op:'key',key:'backspace'})
  if(key)steps.push({op:'key',key})
  return steps
}
