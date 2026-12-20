import test from 'node:test'
import assert from 'node:assert/strict'
import {fileURLToPath} from 'node:url'
import {decodeCommand,discover,dispatchFor,grammarFor,Ledger,observe,stillValid,rejectedBeforeDispatch,needsHuman} from './agent.mjs'
import {loadCatalog} from '../../presets.mjs'
import {StepHistory,WindowHistory} from './history.mjs'

const field={role:'AXTextField',name:'Query',ref:'a'}
const button={role:'AXButton',name:'Submit',ref:'b'}
const scan={complete:true,items:[{role:'AXDocument',name:'Index'},field,button]}
const current=observe(scan,1,Buffer.of(1))

test('a writable combo box offers fill and a list without a reference stays read only',()=>{
  const combo={role:'AXComboBox',name:'Query',ref:'editable'}
  const list={role:'AXComboBox',name:'Category'}
  const screen=observe({...scan,items:[scan.items[0],list,combo,button]},1,Buffer.of(1))
  assert.deepEqual(screen.controls,[combo,button])
  assert.match(screen.summary,/fill 1  ComboBox Query/)
  assert.match(grammarFor(screen,{}),/"fill " \("1"\)/)
  assert.deepEqual(dispatchFor(decodeCommand('fill 1 "sample"'),screen,{},[],null),
    ['gsh',{op:'set',ref:'editable',text:'sample'}])
})

test('human verification pauses autonomous input without blocking ordinary documentation links',()=>{
  assert.equal(needsHuman([{role:'AXDocument',name:'Client Challenge'}]),true)
  assert.equal(needsHuman([{role:'AXTextField',name:'Enter CAPTCHA'}]),true)
  assert.equal(needsHuman([{role:'AXCheckBox',name:'请验证您是真人'}]),true)
  assert.equal(needsHuman([{role:'AXButton',name:'切换到音频验证'}]),true)
  assert.equal(needsHuman([{role:'AXDocument',name:'请稍候…'},{role:'AXStaticText',name:'正在进行安全验证'}]),true)
  assert.equal(needsHuman([{role:'AXDocument',name:'请稍候…'},{role:'AXDocument',name:'Checking your Browser…'}]),true)
  assert.equal(needsHuman([{role:'AXDocument',name:'请稍候…'},{role:'AXStaticText',name:'Loading reports'}]),false)
  assert.equal(needsHuman([{role:'AXLink',name:'CAPTCHA documentation'}]),false)
})

test('a clean memory selection can overlap a dispatch but cannot claim the effect of the pending action',async()=>{
  const h=new StepHistory('async')
  const context={revision:1,signal:new AbortController().signal}
  const screen=observe({...scan,items:[...scan.items,{role:'AXStaticText',name:'Open items 17'}]},1)
  const params={screen,goal:'Count items',plan:'Read both lists',revision:1,step:3,loaded:new Set()}
  const {promise,resolve}=Promise.withResolvers()
  let packet
  h.begin({read(msg){packet=msg;return promise}},params)
  h.record({op:'click',id:2},screen,'click 2')
  assert.ok(packet.review)
  assert.doesNotMatch(packet.task,/Submit/)
  assert.match(h.prior(),/click Submit/)
  assert.doesNotMatch(h.prior(),/Open items/)
  resolve({answer:'2 2',complete:true,reused:0})
  const log=[]
  await h.join(context,x=>log.push(x))
  assert.deepEqual(h.memory,[{screen:1,text:'Open items 17'}])
  assert.deepEqual(log[0].kept,[2])
  h.begin({read:async()=>({answer:'1',complete:true})},params)
  context.revision++
  await h.join(context,x=>log.push(x))
  assert.equal(log[1].discarded,true)
  assert.equal(h.memory.length,1)
  assert.equal(h.pending,undefined)
})

test('step mode does not schedule evaluations or turn old numbers into active control IDs',()=>{
  const h=new StepHistory('step')
  h.begin({read:()=>assert.fail('review should not run')},{})
  h.record({op:'fill',id:1,text:'some value'},current,'fill 1 "some value"')
  assert.match(h.prior(),/fill Query "some value"/)
  assert.doesNotMatch(h.prior(),/fill 1/)
})

test('adaptive memory keeps changed views together and preserves source IDs across a review',()=>{
  const h=new StepHistory('adaptive')
  const changed=observe({...scan,items:[...scan.items,{role:'AXStaticText',name:'New items'}]},2)
  assert.equal(h.collect(current,['Before'],'scroll down',100,1000),undefined)
  assert.equal(h.collect(changed,['After'],'scroll down',200,1000),undefined)
  const candidates=h.collect(changed,['After'],'scroll down',300,1000)
  assert.equal(h.boundary,'repeat')
  assert.deepEqual(candidates,[{screen:2,text:'After'},{screen:1,text:'Before'}])
  h.resetWindow()
  assert.equal(h.collect(current,['Before'],'click 2',749,1000),undefined)
  assert.ok(h.collect(changed,['After'],'read',750,1000))
  assert.equal(h.boundary,'capacity')
})

test('hindsight sees two completed transitions, never the pending action, and restores only recent pixels',async()=>{
  const h=new WindowHistory('delayed')
  const views=[1,2,3,4].map(i=>observe(scan,i,Buffer.of(i)))
  h.track(views[0],{},'click 2')
  h.track(views[1],{receipt:'Page changed'},'read')
  h.track(views[1],{text:'Seven entries'},'scroll down')
  h.track(views[2],{receipt:'Dispatched scroll'},'fill 1 "pending"')
  const packets=[]
  const worker={limit:1000,read:async p=>{
    packets.push(p)
    return p.review?{complete:true,reused:0,answer:'#2 Seven entries'}:{reset:true}
  }}
  h.begin(worker,{goal:'Count items',plan:'Read both lists',step:4,revision:0,used:701})
  assert.equal(packets[0].review,true)
  assert.deepEqual(packets[0].trail.map(x=>x.png[0]),[1,2,3])
  assert.match(packets[0].trail[1].result,/read.*Seven entries.*scroll down/s)
  assert.doesNotMatch(JSON.stringify(packets[0]),/pending/)
  h.record({op:'fill',id:1,text:'pending'},views[2],'')
  await h.join({revision:0,signal:new AbortController().signal},()=>{})
  assert.match(h.prior(),/Seven entries/)
  const r=await h.infer(worker,{},views[3],false,false)
  assert.deepEqual(r.replayed,[2,3])
  assert.equal(packets[1].retain,false)
  assert.deepEqual(packets[1].trail.map(x=>x.png[0]),[2,3])
  assert.match(packets[1].trail[1].result,/pending/)
  assert.equal(h.rotate,false)
})

test('window overflow drops whole old screens, explicit resets never replay expired inputs',async()=>{
  const h=new WindowHistory('window')
  const views=[1,2,3,4].map(i=>observe(scan,i,Buffer.of(i)))
  for(const v of views)h.track(v,{},'look')
  const worker={limit:1000,read:async p=>{
    assert.ok(!p.review)
    return p.trail.length>1?{full:true}:{reset:true}
  }}
  h.begin(worker,{used:710})
  const r=await h.infer(worker,{},views[3],true,true)
  assert.deepEqual(r.replayed,[3])
  h.rotate=true
  const reset=await h.infer(worker,{},views[3],true,false)
  assert.deepEqual(reset.replayed,[])
  assert.equal(h.active.length,0)
})

test('a live bookmark selects original pixels, with no generated note, stale ID or duplicate action',async()=>{
  for(const [choice,revision,expected] of [['1',1,[1,4]],['0',1,[4]],['1',2,[]]]){
    const h=new WindowHistory('bookmark')
    const views=[1,2,3,4,5].map(i=>observe(scan,i,Buffer.of(i)))
    for(const view of views.slice(0,4))h.track(view,{},'click 2')
    const worker={limit:1000,read:async p=>{
      if(p.bookmark){
        assert.equal(p.trail,undefined)
        assert.match(p.grammar,/"0" \| "1" \| "2" \| "3"/)
        assert.doesNotMatch(p.grammar,/"4"|"5"|click/)
        return {complete:true,reused:801,answer:choice}
      }
      assert.deepEqual(p.trail.map(x=>x.png[0]),expected)
      return {reset:true}
    }}
    h.begin(worker,{used:801,revision:1,step:4})
    const log=[]
    await h.join({revision,signal:new AbortController().signal},x=>log.push(x))
    assert.equal(log[0].event,'bookmark')
    assert.equal(log[0].discarded,revision!==1)
    assert.equal(log[0].selected,revision===1?Number(choice):undefined)
    const r=await h.infer(worker,{},views[4],revision!==1,false)
    assert.deepEqual(r.replayed,expected)
    assert.equal(h.selected,undefined)
    assert.deepEqual(h.memory,[])
  }
})

test('only one complete command can address a field or a control',()=>{
  for(const bad of ['click 1\nclick 2','fill 1 "value" click 2','click 0','use a {"key":','point 1001 0']){
    assert.throws(()=>decodeCommand(bad))
  }
  const cmd=decodeCommand('fill 1 "two words"')
  assert.deepEqual(dispatchFor(cmd,current,{}),['gsh',{op:'set',ref:'a',text:'two words'}])
  assert.throws(()=>dispatchFor(cmd,current,{actions:[]}))
  assert.doesNotMatch(grammarFor(current,{actions:[]}),/"fill |"click |"point |"tools"/)
  const grammar=grammarFor(current,{})
  assert.match(grammar,/"fill " \("1"\)/)
  assert.match(grammar,/"click " \("2"\)/)
  assert.doesNotMatch(grammar,/"enter"|"recall "/)
  assert.equal(stillValid(cmd,current,scan),true)
  assert.equal(stillValid(cmd,current,{...scan,items:[button,field]}),false)
  assert.equal(stillValid({op:'point'},current,scan),false)
})

test('only a known pre-dispatch UIA rejection permits another decision',()=>{
  const rejected={ok:false,error:'element_not_actionable'}
  assert.ok(rejectedBeforeDispatch({op:'press'},rejected))
  assert.ok(!rejectedBeforeDispatch({op:'run'},{...rejected,done:1}))
  assert.ok(!rejectedBeforeDispatch({op:'set'},{ok:false,error:'unknown'}))
  assert.ok(!rejectedBeforeDispatch({op:'press'},{ok:false,error:'target_foreground'}))
})

test('a shorter control update never reuses a reference, and a missing prefix restores the full menu',()=>{
  const rows=Array.from({length:18},(_,i)=>({...button,name:'Button '+i,ref:'old'+i}))
  const first=observe({...scan,items:rows},1)
  const next=observe({...scan,items:[...rows.slice(0,17).map((x,i)=>({...x,ref:'new'+i})),field]},2)
  assert.match(next.since(first),/IDs 1-17 unchanged from #1/)
  assert.match(next.since(first),/fill 18/)
  assert.equal(next.since(undefined),next.summary)
  assert.match(next.buttons(1),/click 1  Button Button 0/)
  assert.equal(dispatchFor(decodeCommand('click 1'),next,{})[1].ref,'new0')
})

test('the second text page of an earlier image is recoverable, including repeated rows',()=>{
  const ledger=new Ledger()
  const text=name=>({role:'AXStaticText',name})
  const old=observe({...scan,items:[text('x'.repeat(1651)),text('repeat'),text('repeat')]},1,Buffer.of(1))
  ledger.record(old)
  const reply=ledger.retrieve(decodeCommand('recall 1 2'),observe(scan,2))
  assert.match(reply.text,/Text 2\/2:\nx\nrepeat\nrepeat/)
  assert.equal(reply.png,old.png)
})

test('compaction retains the plan and notes, recall returns historical pixels without rebinding current IDs',()=>{
  const ledger=new Ledger()
  ledger.record(current)
  ledger.retrieve(decodeCommand('plan check both pages'),current)
  ledger.retrieve(decodeCommand('remember row seven'),current)
  const next=observe({...scan,items:[{role:'AXDocument',name:'Details'},button]},2,Buffer.of(2))
  ledger.record(next)
  assert.match(ledger.handoff(),/check both pages[\s\S]*row seven/)
  const data=ledger.retrieve(decodeCommand('recall 1'),next)
  assert.equal(data.png,current.png)
  assert.match(data.text,/Active: Screen #2 Details/)
  assert.equal(dispatchFor(decodeCommand('click 1'),next,{})[1].ref,'b')
})

test('a discovered preset can be filled by the model without extracting arguments from the goal',async()=>{
  const catalog=await loadCatalog(fileURLToPath(new URL('../../Examples/Presets/',import.meta.url)))
  const presets=discover(catalog,[],'NuGet')
  assert.match(grammarFor(current,{},presets),/use nuget@1\.0\.0\/find/)
  const action=decodeCommand('use nuget@1.0.0/find {"query":"Two.Words"}')
  const [,request]=dispatchFor(action,current,{},[],catalog)
  assert.deepEqual(request.steps.map(e=>e.op),['set','press','wait'])
  assert.equal(request.steps[0].text,'Two.Words')
  assert.throws(()=>dispatchFor({...action,args:{query:3}},current,{},[],catalog))
})
