// Opt-in live test, using only a nonactivating window owned by this process.
import assert from 'node:assert/strict'
import {spawn} from 'node:child_process'
import {resolve} from 'node:path'
import {createInterface} from 'node:readline'
import {setTimeout as sleep} from 'node:timers/promises'
import {rpc} from './rpc.mjs'

const fixture=spawn(resolve('build/windows-receiver.exe'),[],{windowsHide:true,stdio:['pipe','pipe','inherit']})
const lines=createInterface({input:fixture.stdout})[Symbol.asyncIterator]()
const tell=async command=>{
  fixture.stdin.write(command+'\n')
  return (await lines.next()).value
}
const client=rpc(resolve(process.env.GSH_MCP_BIN??'build/windows/gsh-mcp.exe'),['--no-animations'])
const call=async(name,args)=>{
  const r=await client.request('tools/call',{name,arguments:args},8000)
  const data=JSON.parse(r.content[0].text)
  assert.ok(!r.isError&&data.ok!==false,JSON.stringify(data).slice(0,600))
  return data
}
const input=(...actions)=>call('screen',{actions,via:'window'})
const events=async condition=>{
  let got
  for(let i=0;i<70;i++){
    got=JSON.parse(await tell('events'))
    if(condition(got))return got
    await sleep(20)
  }
  assert.fail('Receiver events: '+JSON.stringify(got))
}
try{
  const window=Number((await lines.next()).value)
  assert.ok(window&&fixture.pid)
  await client.request('initialize',{clientInfo:{name:'input-test',version:'1'},protocolVersion:'2025-11-25',capabilities:{}})
  client.notify('notifications/initialized',{})
  await call('vision',{action:'connect',window,pid:fixture.pid})
  assert.equal(await tell('trace'),'ready')
  const state=await input({op:'state'})
  assert.deepEqual(state.buttons,[])
  assert.deepEqual(state.heldKeys,[])
  assert.deepEqual(state.supportedButtons,[1,2,3,4,5])
  const moved=await input({op:'move',x:113,y:240},{op:'moveBy',dx:-20,dy:30,durationMs:40})
  assert.equal(moved.result,'dispatched')
  const trace=await events(log=>log.some(([m])=>m===0x2a1))
  const last=trace.filter(([m])=>m===0x200).at(-1)
  assert.deepEqual(last.slice(3),[70,150])
  await input({op:'click'},{op:'scroll',dx:120,dy:240})
  const clicked=await events(log=>log.some(([m])=>m===0x20a))
  assert.ok(clicked.some(([m,,d])=>m===0x20e&&d===120))
  assert.ok(clicked.some(([m,,d])=>m===0x20a&&d===-240))
  assert.ok(clicked.some(([m,,,x,y])=>m===0x201&&x===70&&y===150))
  const held=await input({op:'keyDown',key:'ControlLeft'},{op:'keyDown',key:'ShiftRight'},
    {op:'down',button:'left'},{op:'down',button:'back'})
  assert.deepEqual(held.buttons,[1,4])
  assert.deepEqual(held.heldKeys,['ControlLeft','ShiftRight'])
  await input({op:'moveBy',dx:8,dy:-6})
  await events(log=>log.some(([m,mask,,x,y])=>m===0x200&&mask===45&&x===78&&y===144))
  const released=await input({op:'releaseAll'})
  assert.deepEqual(released.buttons,[])
  assert.deepEqual(released.heldKeys,[])
  const log=await events(log=>log.some(([m,v])=>m===0x101&&v===17))
  assert.ok(log.some(([m,,x])=>m===0x20b&&x===1))
  assert.ok(log.some(([m,,x])=>m===0x20c&&x===1))
  assert.ok(log.some(([m,v])=>m===0x101&&v===16))
  // The original surface owns the drag until up, even over the indicator.
  await input({op:'down',button:'left'},{op:'move',x:700,y:170},{op:'up',button:'left'})
  await events(log=>log.some(([m,,,x,y])=>m===0x202&&x===560&&y===85))
  await events(log=>log.some(([m])=>m===0x2a3))
  // Keyboard releases belong to the original down target. A move alone
  // does not retarget the keyboard from a child Edit to the traced form.
  await input({op:'move',x:75,y:330},{op:'keyDown',key:'KeyW'},{op:'down',button:'middle'})
  const beforeDisconnect=await events(log=>log.some(([m,v])=>m===0x100&&v===87)&&log.some(([m])=>m===0x207))
  assert.ok(!beforeDisconnect.some(([m,v])=>(m===0x101&&v===87)||m===0x208))
  await call('vision',{action:'disconnect'})
  await events(log=>log.some(([m,v])=>m===0x101&&v===87)&&log.some(([m])=>m===0x208))
  await call('vision',{action:'connect',window,pid:fixture.pid})
  assert.equal(await tell('editors'),'ready')
  const key=key=>({op:'key',key})
  const chord=(...keys)=>({op:'chord',keys})
  await input({op:'move',x:188,y:540},{op:'click'},{op:'type',text:'alpha beta'},key('End'))
  assert.equal(await tell('field'),'alpha beta')
  await input({op:'keyDown',key:'ShiftLeft'},key('ArrowLeft'),key('ArrowLeft'))
  assert.equal(await tell('selection'),'ta')
  await input(key('ArrowRight'))
  assert.equal(await tell('selection'),'a')
  await input({op:'keyDown',key:'ControlLeft'},key('ArrowLeft'),{op:'releaseAll'})
  assert.equal(await tell('selection'),'beta')
  await input({op:'type',text:'delta'},key('Home'),chord('ControlLeft','ShiftRight','ArrowRight'))
  assert.equal(await tell('field'),'alpha delta')
  assert.equal(await tell('selection'),'alpha ')
  await input(key('Tab'),{op:'type',text:'one two'},chord('ControlLeft','ShiftLeft','ArrowLeft'))
  assert.equal(await tell('richSelection'),'two')
  await input({op:'type',text:'three'},chord('ShiftLeft','Home'))
  assert.equal(await tell('rich'),'one three')
  assert.equal(await tell('richSelection'),'one three')
  await input(chord('ShiftLeft','Tab'),chord('ControlLeft','KeyA'),{op:'type',text:'done'})
  assert.equal(await tell('field'),'done')
  for (const [command,expected] of [['longField','69999'],['maskedField','3']]) {
    assert.equal(await tell(command),'ready')
    const left=await input(key('ArrowLeft'))
    assert.equal(left.receipts.at(-1).navigation,'keyMessage')
    for(let i=0;i<30 && await tell('caret')!==expected;i++) await sleep(10)
    assert.equal(await tell('caret'),expected)
  }
  assert.equal(await tell('interruptText'),'ready')
  await call('vision',{action:'view'})
  const interrupted=await client.request('tools/call',{name:'screen',arguments:{
    via:'window',actions:[{op:'type',text:'abcdef'}]
  }})
  const receipt=JSON.parse(interrupted.content[0].text)
  assert.equal(await tell('field'),'a',JSON.stringify(receipt))
  assert.equal(receipt.error,'keyboard_target_changed')
  assert.equal(receipt.sent,null)
  assert.equal(receipt.done,0)
  assert.ok(receipt.actionID)
  await call('vision',{action:'disconnect'})
  assert.equal(JSON.parse(await tell('stats')).foreground,false)
  console.log('PASS targeted pointer, hover/leave, scroll, held keys, buttons and disconnect release')
}finally{
  await client.close()
  fixture.stdin.end()
}
