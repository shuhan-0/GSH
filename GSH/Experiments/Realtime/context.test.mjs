import test from 'node:test'
import assert from 'node:assert/strict'
import {TaskContext,answerPrompt,decisionPrompt,tableRows,fileEvidence,focusedMenu,nextIntent,pageText} from './context.mjs'
import {Intervention,taskPresets,presetChoices} from './session.mjs'
import {Catalog,loadCatalog,formOptions} from '../../presets.mjs'
import {fileURLToPath} from 'node:url'

test('adjacent form candidates leave the value to the caller and reject ambiguous controls',async()=>{
  const field={name:'City',role:'AXComboBox',ref:'a',bounds:[20,10,80,30]}
  const button={name:'Go',role:'AXButton',ref:'b',bounds:[108,10,50,30]}
  const [candidate]=formOptions([field,button])
  assert.deepEqual(candidate.required,['value'])
  const catalog=await loadCatalog()
  assert.throws(()=>catalog.expand(candidate.preset,candidate.args),/expected_string/)
  const plan=catalog.expand(candidate.preset,{...candidate.args,value:'Oslo'})
  assert.equal(plan.steps[0].role,'AXComboBox')
  assert.equal(plan.steps[0].text,'Oslo')
  assert.equal(plan.steps[1].name,'Go')
  assert.deepEqual(formOptions([field,button,{...button,bounds:[0,50,35,20]}]),[])
  assert.deepEqual(formOptions([field,button,{...button,name:'More'}]),[])
  assert.deepEqual(formOptions([field,{...button,enabled:false}]),[])
  assert.deepEqual(catalog.expand('ui@1.0.0/inside',{parentRole:'AXRow',parentText:'Entry',role:'AXCell'}).steps[0].within,
    {role:'AXRow',contains:'Entry'})
})

test('do not attribute an adjacent file size to the item in the summary',()=>{
  const goal='查表并报告 Widget 安装包的文件名和大小'
  const cell=(x,y,name)=>({role:'AXCell',name,bounds:[x,y,70,16]})
  const first=tableRows([cell(120,30,'9MB'),cell(10,30,'source.zip')])
  const candidate=fileEvidence(goal,['widget-v3.msi'],first)
  assert.equal(candidate.row,undefined)
  assert.equal(focusedMenu(goal,[],[],false,first,candidate).finish,false)
  const next=tableRows([cell(20,80,'widget-v3.msi'),cell(20,40,'widget-v3.zip'),
    cell(120,41,'7MB'),cell(120,80,'6MB')])
  const visible=fileEvidence(goal,[],next,candidate)
  assert.equal(visible.row,'widget-v3.msi · 6MB')
  assert.equal(focusedMenu(goal,[],[],false,next,visible).finish,true)
  assert.equal(fileEvidence(goal,['widget-v3.msi','widget-v3.zip'],next),undefined)
})

test('explicit navigation and previous observations survive without old action menus',()=>{
  const goal='Click Docs, then open Reference. Report both versions.'
  assert.equal(nextIntent(goal,['Docs']),'Reference')
  assert.equal(nextIntent(goal,['Docs','Reference']),undefined)
  const previous=[{title:'Docs',evidence:'Preview 2.4'}]
  assert.match(answerPrompt(goal,'Release 2.3',previous),/Preview 2.4[\s\S]*Release 2.3/)
  assert.doesNotMatch(answerPrompt('Report the release.','Release 2.3',previous),/Preview/)
})

test('presets are discoverable only at the matching screen with an unambiguous value',async()=>{
  const catalog=await loadCatalog(fileURLToPath(new URL('../../Examples/Presets/',import.meta.url)))
  const items=[{role:'AXDocument',name:'NuGet Gallery | Home'}]
  assert.deepEqual(taskPresets(catalog,[],['A.B','B.C']),[])
  const presets=taskPresets(catalog,[],['A.B'])
  assert.deepEqual(presetChoices(presets,[]),[])
  const [offer]=presetChoices(presets,items)
  assert.deepEqual(offer.action.steps.map(s=>s.op),['set','press','wait'])
  assert.equal(offer.action.steps[0].text,'A.B')
  assert.equal(offer.action.steps[2].contains,'A.B')
  const context=new TaskContext([{when:{role:'AXStaticText',contains:'total'},as:'invoice',note:'Check currency'}])
  const start=context.observe(items,[offer])
  assert.match(start.active,/NuGet/)
  context.remember([{as:'results',role:'AXDocument',name:'Found A.B'}])
  const receipt=context.observe([{role:'AXStaticText',name:'total 6.23 USD'}])
  assert.equal(receipt.expired,true)
  assert.equal(receipt.active,'Check currency')
  const next=context.observe([])
  assert.equal(next.expired,true)
  const turn=decisionPrompt({goal:'Confirm amounts',history:[],options:[],context:next,finish:true})
  assert.doesNotMatch(turn,/NuGet|Check currency/)
  assert.match(turn,/Found A.B.*total 6.23 USD/)
  assert.equal(context.observe([]).expired,false)
})

test('versioned expansion rejects cycles, invalid inputs and injected motion commands',()=>{
  const pack={gsh:1,name:'test',version:'1.0.0',presets:{
    cycle:{description:'nested',steps:[{op:'call',preset:'test@1.0.0/cycle'}]},
    write:{description:'write',params:{s:'string'},steps:[['type','$s']]},
    move:{description:'move',params:{x:'integer'},steps:[['move','$x',9]]}
  }}
  const catalog=new Catalog([pack])
  assert.throws(()=>new Catalog([pack,pack]),/duplicate/)
  assert.throws(()=>catalog.expand('test@1.0.0/cycle'),/recursive/)
  assert.throws(()=>catalog.expand('test@1.0.1/move'),/unknown/)
  assert.throws(()=>catalog.expand('test@1.0.0/move',{x:'3\nclick 2 3'}),/integer/)
  assert.throws(()=>catalog.expand('test@1.0.0/move',{x:1001}),/outside/)
  const s='你好\nclick 100 100'
  assert.equal(catalog.expand('test@1.0.0/write',{s}).steps[0].commands,'type '+JSON.stringify(s))
})

test('table cells stay paired, without the duplicate flat sequence of shifted values',()=>{
  const labels=pageText('Versions',['2026-10-17','1.7.9','2026-10-03','1.7.8','more'],new Set(),
    ['2026-10-17 · 1.7.9','2026-10-03 · 1.7.8'],'List recent dates')
  assert.match(labels,/2026-10-17 · 1\.7\.9\n2026-10-03 · 1\.7\.8/)
  assert.equal(labels.split('1.7.9').length,2)
})

test('an empty search box cannot be submitted before a unique literal is filled',()=>{
  const options=[
    {code:'A',action:{op:'press',name:'Search'}},
    {code:'B',action:{op:'set',ref:'field',text:'A.B',submit:{name:'Search'}}},
    {code:'C',action:{op:'set',ref:'field',text:'A.B'}}
  ]
  const goal='Search for A.B'
  assert.deepEqual(focusedMenu(goal,[],options,false).options.map(x=>x.code),['B','C','T'])
  assert.equal(focusedMenu(goal,[],options,true).options,options)
  assert.equal(focusedMenu(goal,[],options,false,[],undefined,true).options,options)
})

test('remember the field inside the requested result, never a neighbouring result or parent',()=>{
  const row=(name,...bounds)=>({role:'AXRow',name,bounds})
  const items=[row('match total 17',0,0,180,80),row('total 17',10,20,90,15),row('total 20',10,90,90,15)]
  const rule={within:{role:'AXRow',contains:'match'},when:{role:'AXRow',contains:'total'},as:'price'}
  const state=new TaskContext([rule])
  const first=state.observe(items)
  assert.match(first.facts,/"name":"total 17"/)
  assert.doesNotMatch(first.facts,/total 20/)
  assert.equal(state.observe([]).facts,first.facts)
  assert.equal(new TaskContext([rule]).observe([...items,row('match',0,80,180,80)]).facts,'')
})

test('intervening invalidates old decisions and stopping releases paused tasks',async()=>{
  const task=new Intervention(new AbortController().signal,()=>{})
  const initial=await task.checkpoint()
  task.command('pause')
  const blocked=task.checkpoint()
  task.command('+ Read only')
  task.command('resume')
  assert.notEqual(await blocked,initial)
  assert.equal(task.note,'Read only')
  task.command('pause')
  const cancelled=task.checkpoint()
  task.command('stop')
  await assert.rejects(cancelled,/user_stopped/)
})
