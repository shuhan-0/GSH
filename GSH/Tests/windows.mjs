// Exercise the distributable MCP server with a separate receiver. No real user
// windows, remote debugging, desktop selection, or foreground input.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {createInterface} from 'node:readline'
import {setTimeout as sleep} from 'node:timers/promises'
import {resolve} from 'node:path'

const web=process.argv.includes('--webview')
const start=(exe,args=[])=>spawn(exe,args,{windowsHide:true,stdio:['pipe','pipe','inherit']})
const fixture=start(resolve('build',web?'webview-receiver.exe':'windows-receiver.exe'))
const lines=child=>createInterface({input:child.stdout})[Symbol.asyncIterator]()
const read=lines(fixture)
const server=start(process.execPath,[resolve('build/windows/GSH/mcp.mjs')])
const responses=lines(server)
const timeout=setTimeout(()=>{console.error('test timed out');server.stdin.end();fixture.stdin.end();process.exit(1)},35000)
let serial=0
async function tell(command){
  fixture.stdin.write(command+'\n')
  return (await read.next()).value
}
async function request(method,params){
  const id=++serial
  server.stdin.write(JSON.stringify({jsonrpc:'2.0',id,method,params})+'\n')
  const {value}=await responses.next()
  assert.ok(value,'server closed')
  const reply=JSON.parse(value)
  assert.equal(reply.id,id)
  assert.ok(reply.result,JSON.stringify(reply.error))
  return reply.result
}
async function tool(name,args,error){
  const r=await request('tools/call',{name,arguments:args})
  const data=JSON.parse(r.content[0].text)
  if(error)assert.equal(data.error,error,JSON.stringify(data))
  else assert.ok(!r.isError,JSON.stringify(data))
  const images=r.content.slice(1).map(image=>{
    assert.equal(image.type,'image')
    assert.equal(image.mimeType,'image/png')
    const png=Buffer.from(image.data,'base64')
    assert.equal(png.toString('ascii',1,4),'PNG')
    return png
  })
  return {...data,images}
}
const vision=(action,args={},error)=>tool('vision',{action,...args},error)
const hand=(commands,args={})=>tool('hand',{commands,...args})
async function checkBackground(){
  const stats=JSON.parse(await tell('stats'))
  assert.equal(stats.foreground,false,'receiver became system foreground')
  return stats
}
try{
  const window=Number((await read.next()).value)
  assert.ok(window&&fixture.pid)
  await request('initialize',{protocolVersion:'2025-11-25',capabilities:{},clientInfo:{name:'local',version:'1'}})
  server.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
  assert.deepEqual((await request('tools/list')).tools.map(t=>t.name),['vision','hand','gsh'])
  const preset='core@1.0.0/submit'
  const args={field:'Input',value:'预设-731',button:'Confirm test'}
  assert.ok((await tool('gsh',{op:'library'})).presets.some(p=>p.id===preset))
  const preview=await tool('gsh',{op:'library',preset,args})
  assert.deepEqual(preview.steps.map(s=>s.op),['set','press'])
  assert.equal(preview.steps[0].text,args.value)
  await tool('gsh',{op:'library',preset,args:{...args,value:{}}},'invalid_value')
  await vision('connect',{display:'main'},'invalid_arguments')
  const {windows}=await vision('windows',{pid:fixture.pid})
  assert.ok(windows.some(w=>w.window===window))
  const first=await vision('connect',{window,pid:fixture.pid})
  assert.equal(first.control,'background')
  assert.equal(first.backgroundOnly,true)
  assert.equal(first.images.length,1)
  assert.deepEqual(first.imageSize,[800,500])
  await checkBackground()
  if(web){
    const {items}=await vision('elements',{document:true})
    const sizes=await vision('elements',{document:true,filter:{role:'AXCell',contains:'MB'}})
    assert.deepEqual(sizes.items.map(i=>i.name),['31MB','42MB'])
    assert.ok(sizes.items.every(i=>!i.ref))
    const field=items.find(e=>e.name==='Note'&&e.role==='AXTextField')
    assert.ok(field?.ref)
    const value=await tool('gsh',{op:'set',ref:field.ref,text:'后台输入 4621'})
    assert.equal(value.observation,'pixels_changed')
    assert.notDeepEqual(value.images[0],first.images[0])
    assert.equal((await vision('receipt',{actionID:value.actionID})).result,'dispatched')
    const button=await hand('click 500 350 ax\nwait 100')
    assert.equal(button.clickVia,'ax')
    let now=await vision('elements')
    assert.ok(now.items.some(e=>/n=1/.test(e.name)))
    await checkBackground()
    await hand('scroll 610 415 -240\nwait 320')
    now=await vision('elements')
    assert.ok(now.items.some(e=>/y=[1-9]\d*/.test(e.name)))
    await checkBackground()
    console.log('PASS WebView2 button n=1, page scrolled, no foreground event. Value dispatch checked separately from rendered text.')
  }else{
    const crop=await vision('view',{rect:[0,0,.5,1],overview:true})
    assert.equal(crop.images.length,2)
    assert.deepEqual(crop.pixels,[0,0,400,500])
    const base=await vision('status')
    assert.equal(await tell('advance'),'next')
    for(let i=0;i<40&&(await vision('status')).vision.version===base.vision.version;i++)await sleep(20)
    assert.ok((await vision('status')).vision.version>base.vision.version)
    assert.equal((await vision('view',{changedOnly:true})).images.length,0)
    const after=await vision('status')
    assert.equal(after.stats.outside,1)
    assert.equal(after.vision.readbacks,base.vision.readbacks)
    await tool('hand',{commands:'click 396 844',imageID:first.imageID},'stale_image')
    assert.equal((await checkBackground()).presses,0)
    const press=await hand('click 760 540\ntype 后台-6482\nwait 70\nclick 396 844',{imageID:crop.imageID,after:'full'})
    assert.equal(press.clickVia,'ax')
    assert.deepEqual(press.imageSize,[800,500])
    await sleep(100)
    assert.equal(await tell('truth'),'DONE 后台-6482')
    assert.equal((await checkBackground()).presses,1)
    const fresh=await vision('view')
    const marked=await vision('sketch',{commands:'rect 100 200 400 600\ntext 240 540 标注'})
    assert.notDeepEqual(marked.images[0],fresh.images[0])
    await vision('sketch',{commands:'clear'})
    assert.equal(await tell('resize'),'resized')
    for(let i=0;i<60&&(await vision('status')).size?.[0]!==640;i++)await sleep(20)
    const resized=await vision('status')
    assert.deepEqual(resized.size,[640,400])
    assert.ok(resized.captureEpoch>base.captureEpoch)
    await tool('hand',{commands:'click 396 844'},'refresh_view_first')
    assert.deepEqual((await vision('view')).imageSize,[640,400])
    assert.equal(await tell('grow'),'resized')
    for(let i=0;i<80&&(await vision('status')).size?.[0]!==920;i++)await sleep(20)
    assert.deepEqual((await vision('view')).imageSize,[920,560])
    assert.equal((await checkBackground()).presses,1)
    const elements=await vision('elements',{filter:{role:'AXCheckBox'}})
    assert.equal(typeof elements.keyboardReady,'boolean')
    assert.equal(elements.items.length,1)
    assert.equal(elements.items[0].checked,false)
    const check={op:'check',role:'AXCheckBox',name:'Include option',checked:true}
    const pressButton={op:'press',role:'AXButton',name:'Confirm test'}
    await tool('gsh',{op:'run',steps:[pressButton,{...check,checkd:true}]},'invalid_steps')
    await tool('hand',{commands:'click 960 920'},'no_actionable_control')
    const beforeBatch=await vision('status')
    const run=await tool('gsh',{op:'run',steps:[
      {op:'set',role:'AXTextField',name:'Input',text:'批处理-8295'},check,check,pressButton,
      {op:'wait',role:'AXStaticText',contains:'批处理-8295',as:'receipt'}
    ],feedback:'controls',filter:{role:'AXCheckBox'}})
    assert.equal(run.done,4)
    assert.deepEqual(run.observations,[{as:'receipt',role:'AXStaticText',name:'DONE 批处理-8295'}])
    assert.equal(run.skipped,1)
    assert.equal(run.items[0].checked,true)
    assert.equal(run.images.length,0)
    const end=await vision('status')
    assert.equal(end.vision.readbacks,beforeBatch.vision.readbacks)
    assert.equal(await tell('truth'),'DONE 批处理-8295')
    assert.equal(await tell('changes'),'1')
    await tool('hand',{commands:'click 170 760'},'refresh_view_first')
    await tool('gsh',{op:'press',ref:elements.items[0].ref},'stale_ref')
    assert.equal(await tell('changes'),'1')
    assert.equal((await checkBackground()).presses,2)
    const row={role:'AXRow',name:'Item 97'}
    const visible=await vision('elements',{filter:{role:'AXRow'}})
    assert.ok(visible.items.some(e=>e.name==='Item 0'))
    assert.equal(visible.items.some(e=>e.name===row.name),false)
    const selection=await tool('gsh',{op:'run',steps:[
      {op:'reveal',...row},{op:'press',...row},{op:'wait',...row,selected:true}
    ],feedback:'controls',filter:{role:'AXRow',contains:row.name}})
    assert.equal(selection.done,3)
    assert.equal(selection.items[0].selected,true)
    assert.equal(await tell('row'),'97')
    await checkBackground()
    await vision('disconnect')
    const tree=await vision('connect',{window,pid:fixture.pid,feedback:'controls',filter:{role:'AXCheckBox'}})
    assert.equal(tree.images.length,0)
    assert.equal(tree.items[0].checked,true)
    await tool('gsh',{op:'run',steps:[pressButton,{op:'hand',commands:'click 170 760'}]},'refresh_view_first')
    assert.equal((await checkBackground()).presses,2)
    const noFrame=await tool('gsh',{op:'run',steps:[{...check,checked:false}],feedback:'controls',filter:{role:'AXCheckBox'}})
    assert.equal(noFrame.items[0].checked,false)
    assert.equal((await vision('status')).vision.readbacks,0)
    assert.deepEqual((await vision('view',{changedOnly:true})).imageSize,[920,560])
    const form=await tool('gsh',{op:'run',preset,args,feedback:'controls'})
    assert.equal(form.done,2)
    assert.equal(await tell('truth'),'DONE '+args.value)
    assert.equal((await checkBackground()).presses,3)
    console.log('PASS connect and act without any GPU image readback, hand blocked until view')
    console.log('PASS background list scrolled to previously offscreen Item 97, selection checked in UIA and receiver')
    console.log('PASS native controls, set/check once/skip/press/wait in one call, no PNG or extra readback, stale check and unsafe click refused')
    console.log('PASS release MCP: paired PNGs, outside-crop changes with zero extra readback, mapped input, Chinese receiver text, stale view rejection, resize and background state')
  }
  assert.equal((await vision('disconnect')).connected,false)
  await vision('view',{},'connect_first')
}finally{
  server.stdin.end()
  fixture.stdin.end()
  clearTimeout(timeout)
}
