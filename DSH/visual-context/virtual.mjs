import {drag} from './motion.mjs'
// Page-addressed browser input. No global event taps, OS focus changes or listening socket.
import {startChromium} from './chromium.mjs'
import {createHash,randomUUID} from 'node:crypto'
import {setTimeout as sleep} from 'node:timers/promises'
import {performance} from 'node:perf_hooks'

const unit=v=>Number.isFinite(v)&&v>=0&&v<1
const ms=t=>Math.round((performance.now()-t)*10)/10
export async function launchBrowser(){
  const browser=await startChromium()
  const {call,close}=browser
  const pages=new Map()
  let active
  async function list(){
    const {targetInfos}=await call('Target.getTargets')
    return targetInfos.filter(t=>t.type==='page').map(t=>({page:t.targetId,title:t.title,url:t.url,selected:t.targetId===active}))
  }
  async function select(page){
    if(!(await list()).some(t=>t.page===page))throw Error('page_missing')
    if(!pages.has(page)){
      const {sessionId}=await call('Target.attachToTarget',{targetId:page,flatten:true})
      const sendPage=(method,params)=>call(method,params,sessionId)
      pages.set(page,new Page(page,sendPage))
    }
    active=page
    return pages.get(page)
  }
  async function open(url='about:blank',width=1280,height=800,dpr=1){
    // Give each explicitly opened page a visible renderer inside headless Chrome.
    // Background tabs can acknowledge input without updating the PDF viewer.
    const {targetId}=await call('Target.createTarget',{url:'about:blank',background:true,newWindow:true})
    const p=await select(targetId)
    await p.resize(width,height,dpr)
    if(url!=='about:blank') await p.navigate(url)
    return p
  }
  try{await call('Browser.getVersion')}catch(e){await close();throw e}
  return {open,select,list,close,get page(){return pages.get(active)},get closed(){return browser.closed}}
}

export class Page{
  constructor(id,call){this.id=id;this.call=call;this.dpr=1;this.seq=0;this.epoch=0;this.refs=new Map()}
  async resize(width,height,dpr=1){
    if(![width,height].every(n=>Number.isInteger(n)&&n>0&&n<=8192)||!(dpr>0&&dpr<=4)||width*height*dpr*dpr>33554432)throw Error('invalid_viewport')
    await this.call('Emulation.setDeviceMetricsOverride',{width,height,deviceScaleFactor:dpr,mobile:false})
    this.dpr=dpr
    this.epoch++
  }
  async navigate(url){
    if(!['http:','https:'].includes(new URL(url).protocol))throw Error('http_url_required')
    const result=await this.call('Page.navigate',{url})
    if(result.errorText)throw Error(result.errorText)
    this.refs.clear();this.epoch++;this.seq++
    const until=performance.now()+3000
    while(performance.now()<until){
      const {frameTree}=await this.call('Page.getFrameTree')
      if(!result.loaderId||frameTree.frame.loaderId===result.loaderId)break
      await sleep(30)
    }
    return result
  }
  async viewport(){
    const {cssVisualViewport:v}=await this.call('Page.getLayoutMetrics')
    return {width:v.clientWidth,height:v.clientHeight,left:v.pageX,top:v.pageY}
  }
  async elements({bounds=false,includeText=false}={}){
    const boxes=new Map()
    if(bounds){
      // One layout snapshot, not a protocol round trip per node.
      const {documents:[doc]}=await this.call('DOMSnapshot.captureSnapshot',{computedStyles:[]})
      doc.layout.nodeIndex.forEach((index,i)=>{
        const [x,y,w,h]=doc.layout.bounds[i]
        boxes.set(doc.nodes.backendNodeId[index],[x-(doc.scrollOffsetX??0),y-(doc.scrollOffsetY??0),w,h])
      })
    }
    await this.call('Accessibility.enable')
    const {nodes}=await this.call('Accessibility.getFullAXTree')
    const refs=new Map(),items=[]
    for(const node of nodes){
      const role=node.role?.value,name=node.name?.value??''
      if(!node.backendDOMNodeId||node.ignored||!role||(role==='StaticText'&&!includeText)||['none','generic','InlineTextBox','RootWebArea'].includes(role))continue
      const ref='@'+this.id.slice(0,8)+'-'+node.backendDOMNodeId
      refs.set(ref,node.backendDOMNodeId)
      items.push({ref,role,name,...(includeText&&node.description?.value?{description:node.description.value}:{}),
        ...(bounds?{bounds:boxes.get(node.backendDOMNodeId)??null}:{})})
    }
    this.refs=refs
    return items
  }
  async point(a,scroll=true){
    if(a.ref){
      const backendNodeId=this.refs.get(a.ref)
      if(!backendNodeId)throw Error('unknown_ref')
      if(scroll)await this.call('DOM.scrollIntoViewIfNeeded',{backendNodeId})
      const {model}=await this.call('DOM.getBoxModel',{backendNodeId})
      const [x,y,,,right,bottom]=model.border
      const p={x:(x+right)/2,y:(y+bottom)/2}
      const {frameTree}=await this.call('Page.getFrameTree')
      const {executionContextId}=await this.call('Page.createIsolatedWorld',{frameId:frameTree.frame.id,worldName:'gsh-hit-test'})
      const {object}=await this.call('DOM.resolveNode',{backendNodeId,executionContextId})
      try{
        const {result}=await this.call('Runtime.callFunctionOn',{objectId:object.objectId,
          functionDeclaration:'function(x,y){return this.contains(this.ownerDocument.elementFromPoint(x,y))}',
          arguments:[{value:p.x},{value:p.y}]})
        if(!result.value)throw Error('ref_occluded')
      }finally{await this.call('Runtime.releaseObject',{objectId:object.objectId}).catch(()=>{})}
      return p
    }
    if(!unit(a.x)||!unit(a.y))throw Error('normalized_point_required')
    const v=await this.viewport()
    return {x:a.x*v.width,y:a.y*v.height}
  }
  async scrollProbe(point){
    const {frameTree}=await this.call('Page.getFrameTree')
    const {executionContextId}=await this.call('Page.createIsolatedWorld',{frameId:frameTree.frame.id,worldName:'gsh-hit-test'})
    // Hold the original chain even when new elements scroll under the pointer.
    const {result}=await this.call('Runtime.evaluate',{contextId:executionContextId,
      expression:`((x,y)=>{
        const items=[]
        let el=document.elementFromPoint(x,y)
        while(el){
          if(el!==document.scrollingElement&&el.clientHeight>0&&el.scrollHeight>el.clientHeight&&
            /^(auto|scroll|overlay)$/.test(getComputedStyle(el).overflowY))items.push(el)
          el=el.parentElement
        }
        return items
      })(${point.x},${point.y})`})
    const objectId=result.objectId
    if(!objectId)throw Error('missing_scroll_context')
    return {
      read:async()=>{
        const {result}=await this.call('Runtime.callFunctionOn',{objectId,returnByValue:true,
          functionDeclaration:'function(){return this.map(el=>el.isConnected?[el.scrollTop,el.clientHeight]:null)}'})
        if(!Array.isArray(result.value))throw Error('scroll_context_lost')
        return result.value
      },
      release:()=>this.call('Runtime.releaseObject',{objectId}).catch(()=>{})
    }
  }
  async act(a,signal){
    try{return await this.perform(a,signal)}
    catch(e){
      if((a.ref||a.toRef)&&/unknown_ref|Node does not have a layout object|Could not find node|No node with given id|Could not compute box model|Node is detached/i.test(e.message))
        throw Error("stale_ref")
      throw e
    }
  }
  async perform(a,signal){
    if(this.dragging)throw Error('pointer_busy')
    if(a.op==='drag')return drag(this,a,signal)
    signal?.throwIfAborted()
    const start=performance.now()
    const actionID=randomUUID(),op=a.op
    let p
    if(['click','move','scroll'].includes(op))p=await this.point(a)
    signal?.throwIfAborted()
    if(op==='type'&&a.ref){
      const backendNodeId=this.refs.get(a.ref)
      if(!backendNodeId)throw Error("unknown_ref")
      await this.call("DOM.focus",{backendNodeId})
    }
    const before=await this.viewport()
    let probe,initial=[],last=[],probeError
    try{
      if(op==='scroll'){
        try{
          probe=await this.scrollProbe(p)
          initial=last=await probe.read()
        }catch(e){probeError=e.message}
      }
      signal?.throwIfAborted()
      const sent=performance.now()
      if(op==='scroll'){
        if(!Number.isFinite(a.pages)&&!Number.isFinite(a.delta))throw Error('pages_required')
        await this.call('Input.dispatchMouseEvent',{type:'mouseWheel',...p,deltaX:0,deltaY:Number.isFinite(a.delta)?-a.delta:(initial[0]?.[1]??before.height)*a.pages})
      }else if(op==='click'){
        const props={...p,button:'left',clickCount:1}
        await this.call('Input.dispatchMouseEvent',{type:'mousePressed',...props,buttons:1})
        await this.call('Input.dispatchMouseEvent',{type:'mouseReleased',...props,buttons:0})
      }else if(op==='move')await this.call('Input.dispatchMouseEvent',{type:'mouseMoved',...p})
      else if(op==='type'){
        if(typeof a.text!=='string')throw Error('text_required')
        await this.call('Input.insertText',{text:a.text})
      }else if(op==='key'){
        const parts=String(a.key).toLowerCase().split('+'),base=parts.pop()
        const keys={PageDown:34,PageUp:33,Enter:13,Escape:27,Tab:9,ArrowDown:40,ArrowUp:38,ArrowLeft:37,ArrowRight:39,Backspace:8,Home:36,End:35,Space:32,Delete:46}
        const alias=new Map([['return','Enter'],['esc','Escape'],['down','ArrowDown'],['up','ArrowUp'],['left','ArrowLeft'],['right','ArrowRight'],['delete','Backspace'],['forwarddelete','Delete']])
        const key=alias.get(base)??Object.keys(keys).find(k=>k.toLowerCase()===base)??base
        const letter=/^[a-z0-9]$/.test(key)
        if(!letter&&!Object.hasOwn(keys,key))throw Error('unsupported_key')
        let modifiers=0
        for(const mod of parts){
          const mask=new Map([['cmd',4],['ctrl',2],['shift',8],['opt',1]]).get(mod)
          if(!mask||(modifiers&mask))throw Error('invalid_modifier')
          modifiers|=mask
        }
        const code=letter?(/^[0-9]$/.test(key)?'Digit':'Key')+key.toUpperCase():key
        const props={key:key==='Space'?' ':key,code,modifiers,windowsVirtualKeyCode:letter?key.toUpperCase().charCodeAt(0):keys[key]}
        const commands=key==='a'&&(modifiers===4||modifiers===2)?['selectAll']:undefined
        await this.call('Input.dispatchKeyEvent',{type:'rawKeyDown',...props,commands})
        await this.call('Input.dispatchKeyEvent',{type:'keyUp',...props})
      }else throw Error('unknown_op')
      this.seq++
      const posted=performance.now()
      let after=null,observationError,firstChangeMs=null,stableSince=null,settled=false
      try{
        do{
          const prev=after??before
          after=await this.viewport()
          if(op!=='scroll')break
          const chain=probe?await probe.read():[]
          const changed=chain.some((item,i)=>item&&last[i]&&item[0]!==last[i][0])
          last=chain
          if(after.top!==prev.top||changed){
            firstChangeMs??=ms(posted)
            stableSince=performance.now()
          }
          if(stableSince!==null&&ms(stableSince)>=65){settled=true;break}
          if(ms(posted)>=(firstChangeMs===null?300:850))break
          await sleep(16,undefined,{signal})
        }while(true)
      }catch(e){observationError=e.message}
      return {page:this.id,actionID,op,dispatched:true,scrollY:[before.top,after?.top??null],observationError,...(op==="scroll"?{firstChangeMs,settled,probeError,
          containers:initial.map((entry,i)=>({height:entry?.[1],scrollY:[entry?.[0],last[i]?.[0]??null]}))}:{}),
        timing:{prepareMs:Math.round(sent-start),dispatchMs:Math.round(posted-sent),observeMs:ms(posted)}}
    }finally{if(probe)await probe.release()}
  }
  async capture(rect=[0,0,1,1],maxEdge=1024){
    const v=await this.viewport()
    const [x,y,w,h]=rect??[0,0,1,1]
    const width=w*v.width,height=h*v.height
    const scale=maxEdge?Math.min(1,maxEdge/(this.dpr*Math.max(width,height))):1
    const {data}=await this.call('Page.captureScreenshot',{format:'png',captureBeyondViewport:false,
      clip:{x:v.left+x*v.width,y:v.top+y*v.height,width,height,scale}})
    const png=Buffer.from(data,'base64')
    const version=createHash('sha256').update(png).digest('hex')
    return {version,png,imageID:version.slice(0,12),size:[v.width,v.height],imageSize:[png.readUInt32BE(16),png.readUInt32BE(20)],pixels:[x*v.width,y*v.height,width,height]}
  }
}
