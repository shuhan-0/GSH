// Only target our own background fixture. No external adapter or system input.
import {register} from './plugin.mjs'
import {fileURLToPath} from 'node:url'
import {spawn,execFileSync} from 'node:child_process'
import {createInterface} from 'node:readline'
import {join} from 'node:path'
import {setTimeout as sleep} from 'node:timers/promises'
import assert from 'node:assert/strict'
if(process.env.CODEX_SANDBOX==='seatbelt')throw Error('requires normal macOS registration')
const windows=process.platform==='win32'
const socket=windows?'gsh:stdio:offline':join(execFileSync('/usr/bin/getconf',['DARWIN_USER_TEMP_DIR'],{encoding:'utf8'}).trim(),'gsh-studio','shell.sock')
const startFixture=()=>spawn(process.env.GSH_FIXTURE??fileURLToPath(new URL(windows?'../../build/windows-receiver.exe':'../../build/tests/GSH Studio.app/Contents/MacOS/GSHInspector',import.meta.url)),['--fixture','--background-check'],{windowsHide:true,stdio:['pipe','pipe','ignore']})
const fixture=startFixture()
const lines=createInterface({input:fixture.stdout})[Symbol.asyncIterator]()
let tool,stream,gsh,hand,midStream
const frames=[]
const ctx={effect(){},on(_,f){stream=f},get:()=>{throw Error("unexpected question")},
  tools:{register:t=>{if(t.name==='hand')hand=t; if(t.name==='vision')tool=t; if(t.name==='gsh')gsh=t}},
  attachments:{saveImage:async({data})=>{assert.equal(data.subarray(1,4).toString(),'PNG');return {id:'fixture'}}},
  llm:{resolveModelInfo:async()=>({inputModalities:['image']}),prepareCall:async()=>({config:{},inputModalities:['image'],async *stream(r){
    frames.push(r.messages.at(-1).content[0].text)
    if(midStream)await midStream()
    yield {type:'finish',reason:{kind:'stop'}}
  }})}}
register(ctx,{defineTool:t=>t,isAgentLoopRequest:()=>true,createUserMessage:m=>m},socket)
const options={provider:'fixture',model:'local'}
const call=async(action,args={})=>JSON.parse(await tool.execute({action,...args},{agent:{session:{id:'test'},options}}))
const step=async()=>Array.fromAsync(stream({...options,sessionId:'test',messages:[]},async function*(){}))
async function waitForWindow(pid,window){
  for(let i=0;i<16;i++){
    const list=await call('windows',{pid})
    if(list.windows?.some(w=>w.window===window))return
    await sleep(80)
  }
  throw Error('fixture not ready')
}
try{
  const window=Number((await lines.next()).value)
  assert.ok(window&&fixture.pid)
  await waitForWindow(fixture.pid,window)
  const state=await call('connect',{pid:fixture.pid,window})
  assert.equal(state.connected,true,JSON.stringify(state))
  assert.equal(state.window,window)
  await step()
  assert.match(frames[0]??'',/auto-view/,JSON.stringify(await call('status')))
  fixture.stdin.write('advance\n')
  assert.equal((await lines.next()).value,'next')
  await sleep(1150)
  await step()
  assert.equal(frames.length,2)
  assert.notEqual(frames[0].split('imageID ')[1],frames[1].split('imageID ')[1])
  if(process.argv.includes('--listen')){
    if(windows){fixture.stdin.write('hide\n');assert.equal((await lines.next()).value,'hidden');await sleep(150)}
    assert.ok(state.axTrusted,'AX unavailable; skipped control to avoid prompting')
    assert.equal(state.control,'background',JSON.stringify(state))
    const program=args=>gsh.execute(args,{agent:{session:{id:'test'},options}})
    const save=await program({op:'save',name:'confirm',when:{role:'AXButton',name:'Confirm test'},region:[.08,.80,.22,.08],duringStream:true})
    assert.ok(save.ok,JSON.stringify(save))
    const send=async cmd=>{fixture.stdin.write(cmd+'\n');return (await lines.next()).value}
    midStream=async()=>{
      await sleep(450)
      const initial=(await program({op:'list'})).presets[0]
      assert.equal(await send('advance'),'next')
      await sleep(240)
      const before=(await program({op:'list'})).presets[0]
      assert.equal(before.wakes,initial.wakes,JSON.stringify(before))
      const t=performance.now()
      assert.equal(await send('prompt'),'shown')
      let truth
      do{
        await sleep(15)
        truth=await send('truth')
      }while(!truth.startsWith('DONE')&&performance.now()-t<2200)
      const elapsed=Math.round(performance.now()-t)
      const result=await program({op:'list'})
      assert.ok(truth.startsWith('DONE'),JSON.stringify(result))
      let receipt
      do{
        await sleep(30)
        receipt=await program({op:'list'})
        assert.ok(receipt.ok,JSON.stringify(receipt))
      }while(!receipt.presets[0].runs&&performance.now()-t<2200)
      assert.equal(receipt.presets[0].runs,1,JSON.stringify(receipt))
      console.log('PASS GPU event -> AXPress before stream finish; observed within',elapsed,'ms')
    }
    await call('refresh')
    await step()
    midStream=null
    await step()
    assert.match(frames.at(-1),/runs.*1/)
  }
  if(process.argv.includes('--switch')){
    const other=startFixture()
    try{
      const reader=createInterface({input:other.stdout})[Symbol.asyncIterator]()
      const target=Number((await reader.next()).value)
      assert.ok(target&&other.pid)
      await waitForWindow(other.pid,target)
      const b=await call('connect',{window:target,pid:other.pid})
      assert.equal(b.control,'background',JSON.stringify(b))
      const before=frames.length
      await step()
      assert.equal(frames.length,before+1,'missing new window frame')
      const result=await hand.execute({commands:'click 380 540\nwait 100\ntype 3629\nwait 80\nclick 198 844'},{agent:{session:{id:'test'},options}})
      assert.equal(JSON.parse(result).ok,true,result)
      await sleep(300)
      other.stdin.write('truth\n')
      assert.equal((await reader.next()).value,'DONE 3629')
      assert.equal((await call('connect',{window,pid:fixture.pid})).window,window)
      fixture.stdin.write('truth\n')
      assert.notEqual((await lines.next()).value,'DONE 3629')
      console.log('PASS A → B → A, background input and receiver readback')
    }finally{other.stdin.end()}
  }
  console.log('PASS discovery -> PID + ID -> isolated native capture -> two auto-updated views')
}finally{fixture.stdin.end();await call('disconnect')}
