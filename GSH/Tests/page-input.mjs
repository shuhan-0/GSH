// Windows, opt-in. Exercise the shipping MCP over stdio against a local form.
import {createServer} from 'node:http'
import {once} from 'node:events'
import {resolve} from 'node:path'
import assert from 'node:assert/strict'
import {rpc} from './rpc.mjs'

const events=[]
const submissions=[]
const doubleClicks=[]
const server=createServer((req,res)=>{
  if(req.url.startsWith('/input-events?')){
    events.push(...JSON.parse(decodeURIComponent(req.url.split('?')[1])))
    res.writeHead(204).end()
    return
  }
  if(req.url==='/input'){
    res.setHeader('Content-Type','text/html; charset=utf-8')
    res.end(`<title>Input events</title><style>body{height:100vh}input{position:fixed;inset:20%;width:60%;height:60%}</style>
      <input aria-label="Typed value"><script>
      const field=document.querySelector('input')
      addEventListener('contextmenu',e=>e.preventDefault())
      const log=[]
      for(const type of ['mousemove','mousedown','mouseup','keydown','keyup','wheel','input'])
        addEventListener(type,e=>{
          log.push([type,e.code,e.buttons,e.shiftKey,e.ctrlKey,e.deltaX,e.deltaY,e.button,e.key,e.location,field.value,e.timeStamp])
          if(e.code==='F9'&&type==='keyup')
            fetch('/input-events?'+encodeURIComponent(JSON.stringify(log)))
          if(type==='wheel'||e.ctrlKey||e.code==='F9')e.preventDefault()
        },{passive:false})
      </script>`)
    return
  }
  if(req.url.startsWith('/double/')){
    doubleClicks.push(req.url)
    res.writeHead(204).end()
    return
  }
  if(req.url.startsWith('/ok?'))submissions.push(req.url)
  const title=req.url==='/one'?'Page One':'Page Two'
  res.setHeader('Content-Type','text/html; charset=utf-8')
  if(req.url==='/limited'){
    res.end('<title>Limited</title><form action="/ok"><input name="short" aria-label="Short code" maxlength="3" '+
      'oninput="this.value=this.value.slice(0,3)" onchange="this.value=this.value.slice(0,3)">'+
      '<button type="submit">Submit code</button></form>')
    return
  }
  if(req.url==='/gutters'){
    res.end('<!doctype html><title>Gutters</title><style>body{width:160vw;height:180vh}'+
      'input{position:fixed;left:94%;top:50%;width:16px;height:16px;margin:0}</style>'+
      '<input type="checkbox" aria-label="Review">')
    return
  }
  if(req.url==='/many'){
    res.end('<title>Many</title><style>main{display:grid;grid-template-columns:repeat(30,24px)}button{height:20px}</style>'+
      '<button aria-label="'+'x'.repeat(3000)+'">A</button><main>'+
      Array.from({length:540},(_,i)=>'<button aria-label="Cell '+i+'">'+i+'</button>').join('')+'</main>')
    return
  }
  res.end('<title>'+title+'</title><h1>'+title+'</h1><form action="/ok"><input name="q" aria-label="Search" value="old" style="position:fixed;left:15%;top:25%;width:70%;height:50%"></form>'+
    '<script>document.querySelector("input").ondblclick=e=>fetch("/double/"+e.detail+"/"+e.target.value.length)</script>')
})
server.listen(0,'127.0.0.1')
await once(server,'listening')
const url='http://127.0.0.1:'+server.address().port
const client=rpc(resolve(process.env.GSH_MCP_BIN??process.argv[2]??'build/windows/gsh-mcp.exe'),['--no-animations'])
const call=async(name,args={})=>{
  const reply=await client.request('tools/call',{name,arguments:args})
  const data=JSON.parse(reply.content[0].text)
  assert.ok(!reply.isError&&data.ok!==false,JSON.stringify(data).slice(0,500))
  return data
}
try{
  await client.request('initialize',{clientInfo:{name:'page_test',version:'1'},protocolVersion:'2025-06-18',capabilities:{}})
  client.notify('notifications/initialized',{})
  const one=await call('vision',{action:'browser',url:url+'/one',full:true})
  const imageOnly=data=>{
    assert.ok(data.imageID && data.imageSize)
    for(const key of ['items','visibleText','pageTitle','pageUrl','context'])assert.ok(!(key in data), key)
  }
  imageOnly(one)
  assert.equal(one.backgroundOnly,false)
  const two=await call('vision',{action:'browser',url:url+'/two',feedback:'both',filter:{role:'textfield'}})
  assert.equal(two.pageTitle,'Page Two')
  assert.equal(two.items.length,1)
  assert.equal(two.items[0].name,'Search')
  assert.equal(two.reused,true)
  assert.equal(one.pid,two.pid)
  assert.equal(one.window,two.window)
  const invalid=await client.request('tools/call',{name:'screen',arguments:{
    actions:[{op:'click',text:'Search'}]
  }})
  assert.equal(JSON.parse(invalid.content[0].text).error,'invalid_action_fields')
  const back=await call('screen',{op:'key',key:'BrowserBack',waitMs:700})
  imageOnly(back)
  assert.equal(back.result,'dispatched')
  const page=await call('vision',{action:'context',document:true,feedback:'image'})
  assert.match(JSON.stringify(page),/Page One/)
  assert.ok(page.context.snapshot&&page.imageID)
  const combined=await call('vision',{action:'context',document:true,feedback:'both',filter:{contains:'Search'}})
  assert.ok(combined.context.snapshot&&combined.imageID&&combined.items.some(i=>i.ref))
  const view=await call('vision',{action:'view',document:true,feedback:'both',filter:{role:'AXTextField',contains:'Search'}})
  assert.ok(view.imageID&&view.items[0].ref)
  const inputs=await call('vision',{action:'elements',document:true,feedback:'image',filter:{role:'AXTextField'}})
  assert.ok(inputs.imageID&&inputs.items[0].ref)
  const read=await call('vision',{action:'read',role:'textfield',contains:'Search'})
  assert.equal(read.observations[0].items[0].name,'Search')
  const edit=await call('control',{op:'set',name:'Search',text:'Δ 42'})
  assert.equal(edit.result,'dispatched')
  assert.equal(edit.valueMatched,true)
  assert.equal((await call('vision',{action:'receipt',actionID:edit.actionID})).valueMatched,true)
  const long=await call('control',{op:'set',name:'Search',text:'x'.repeat(70000)})
  assert.equal(long.result,'dispatched')
  await call('vision',{action:'view'})
  const [w,h]=back.imageSize
  await call('screen',{op:'click',x:500,y:500,count:2})
  assert.deepEqual(doubleClicks,['/double/2/70000'])
  const sent=await call('screen',{actions:[
    {op:'click',x:500,y:500},
    {op:'chord',keys:['ControlLeft','KeyA']},{op:'type',text:'22 419'},{op:'key',key:'Enter'}
  ],waitMs:700})
  assert.deepEqual(sent.lastClickPoint,[500,500])
  imageOnly(sent)
  assert.equal(sent.result,'dispatched')
  assert.deepEqual(submissions,['/ok?q=22+419'])
  await call('vision',{action:'browser',url:url+'/limited'})
  const mismatch=await client.request('tools/call',{name:'control',arguments:{actions:[
    {op:'set',role:'AXTextField',name:'Short code',text:'67890'},
    {op:'press',role:'AXButton',name:'Submit code'}
  ]}})
  const failed=JSON.parse(mismatch.content[0].text)
  assert.equal(failed.error,'value_mismatch',JSON.stringify(failed).slice(0,600))
  assert.equal(failed.sent,true)
  assert.equal(failed.valueMatched,false)
  const receipt=await call('vision',{action:'receipt',actionID:failed.actionID})
  assert.equal(receipt.result,'dispatched')
  assert.equal(receipt.valueMatched,false)
  assert.deepEqual(submissions,['/ok?q=22+419'])
  await call('vision',{action:'browser',url:url+'/gutters'})
  const review={op:'check',name:'Review',checked:true}
  for(const region of [{full:true},{rect:[425,425,565,570]}]){
    const frame=await call('vision',{action:'view',...region,document:true,feedback:'both',filter:{contains:'Review'}})
    const [l,t,bw,bh]=frame.items[0].imageBounds
    await call('screen',{op:'click',x:Math.round(l+bw/2),y:Math.round(t+bh/2)})
    const already=await call('control',review)
    assert.equal(already.skipped,1,'screen click missed the checkbox')
    assert.equal(already.checked,true)
    assert.ok(!already.actionID)
    const reset=await call('control',{...review,checked:false})
    assert.equal(reset.checked,false)
    assert.equal(reset.done,1)
    assert.ok(reset.actionID)
  }
  await call('vision',{action:'browser',url:url+'/many'})
  const getButtons=()=>call('vision',{action:'elements',document:true,filter:{role:'AXButton',limit:600}})
  const buttons=await getButtons()
  assert.equal(buttons.complete,true)
  assert.equal(buttons.items.length,541)
  assert.equal(buttons.items[0].name.length,3000)
  const last=buttons.items.at(-1)
  assert.equal(last.name,'Cell 539')
  assert.ok(last.ref)
  assert.equal((await getButtons()).items.at(-1).ref,last.ref)
  const found=await call('vision',{action:'elements',query:'cELL 53',filter:{role:'button',limit:3},feedback:'both'})
  assert.equal(found.matched,11)
  assert.equal(found.omitted,8)
  assert.equal(found.items.length,3)
  assert.ok(found.items.every(item=>item.ref && item.imageBounds?.length===4))
  const alias=await call('vision',{action:'elements',query:'Cell 539',filter:{role:'button'}})
  assert.equal(alias.items[0].ref,last.ref)
  const ambiguous=await client.request('tools/call',{name:'control',arguments:{op:'press',contains:'Cell 53'}})
  const rejected=JSON.parse(ambiguous.content[0].text)
  assert.equal(rejected.error,'ambiguous_element')
  assert.equal(rejected.done,0)
  assert.equal(rejected.matches.length,11)
  assert.equal(rejected.matches.at(-1).ref,last.ref)
  assert.equal(rejected.matches.at(-1).imageBounds.length,4)
  await call('control',{op:'press',ref:last.ref})
  const named=await call('control',{op:'press',role:'button',contains:'ell 539'})
  assert.equal(named.result,'dispatched')
  assert.equal(named.via,'ax')
  assert.ok(named.actionID && named.observation)
  const clicked=await call('screen',{op:'click',x:220,y:808,waitMs:0})
  assert.deepEqual(clicked.lastClickPoint,[220,808])
  const inputPage=await call('vision',{action:'browser',url:url+'/input'})
  const [iw,ih]=inputPage.imageSize
  const drag=await call('screen',{op:'drag',x:400,y:400,
    toX:600,toY:600,durationMs:80})
  assert.equal(drag.done,1)
  assert.deepEqual(drag.receipts.map(e=>e.op),['move','down','move','up'])
  assert.deepEqual(drag.buttons,[])
  const start=await call('screen',{actions:[
    {op:'move',x:500,y:500},
    {op:'click'},{op:'key',key:'KeyA'},{op:'chord',keys:['ShiftRight','KeyB']},
    {op:'keyDown',key:'ShiftLeft'},{op:'down',button:'left'},
    {op:'moveBy',dx:24,dy:10,durationMs:65}
  ]})
  assert.equal(start.via,'page')
  assert.deepEqual(start.buttons,[1])
  assert.deepEqual(start.heldKeys,['ShiftLeft'])
  assert.equal(start.done,7)
  const held=await call('screen',{actions:[{op:'state'}]})
  assert.deepEqual(held.buttons,[1])
  const released=await call('screen',{actions:[
    {op:'up',button:1},{op:'keyUp',key:'ShiftLeft'},
    {op:'chord',keys:['ControlLeft','ShiftLeft','KeyK']},
    {op:'scroll',dx:20,dy:120},{op:'wait',ms:100},
    {op:'down',button:'right'},{op:'wait',ms:90},{op:'up',button:'right'},
    {op:'key',key:'F9'},{op:'state'}
  ]})
  assert.deepEqual(released.buttons,[])
  assert.deepEqual(released.heldKeys,[])
  for(let n=0;n<60&&!events.length;n++)await new Promise(resolve=>setTimeout(resolve,50))
  assert.deepEqual(events.filter(e=>e[0]==='input').map(e=>e[10]),['a','aB'],JSON.stringify(events))
  for(const [code,key,location] of [['KeyA','a',0],['KeyB','B',0],['ShiftLeft','Shift',1],['ShiftRight','Shift',2]]){
    assert.ok(events.some(e=>e[0]==='keydown'&&e[1]===code&&e[8]===key&&e[9]===location),JSON.stringify(events))
  }
  const dragStart=events.findIndex(([type])=>type==='mousedown')
  const dragEnd=events.findIndex(([type])=>type==='mouseup')
  assert.ok(dragStart>=0&&dragEnd>dragStart&&events.slice(dragStart,dragEnd).some(([type,,buttons])=>type==='mousemove'&&buttons===1))
  const rightDown=events.find(e=>e[0]==='mousedown'&&e[7]===2&&e[2]===2)
  const rightUp=events.find(e=>e[0]==='mouseup'&&e[7]===2&&e[2]===0)
  assert.ok(rightDown&&rightUp&&rightUp[11]-rightDown[11]>=75,JSON.stringify(events))
  assert.ok(events.some(([t,,buttons,shift])=>t==='mousemove'&&buttons===1&&shift),JSON.stringify(events))
  assert.ok(events.some(([t,k,,shift,ctrl])=>t==='keydown'&&k==='KeyK'&&shift&&ctrl))
  assert.ok(events.some(([t,,,,,dx,dy])=>t==='wheel'&&dx>0&&dy>0))
  assert.ok(events.some(([t,,buttons])=>t==='mouseup'&&buttons===0))
  const status=await call('vision',{action:'status'})
  assert.equal(status.foreground,false)
  console.log('PASS: window reuse, history, click coordinates, long input, single submit, large control tree, live refs and unique substring.')
}finally{
  await client.close()
  server.close()
}
