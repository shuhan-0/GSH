// Optional GPU integration test. Equal prefixes, equal text, different pixels.
import {test} from 'node:test'
import assert from 'node:assert/strict'
import {crc32,deflateSync} from 'node:zlib'
import {directWorker} from './direct.mjs'
import {apiWorker} from './api.mjs'

const uint=x=>{const b=Buffer.alloc(4);b.writeUInt32BE(x);return b}
function chunk(tag,bytes){
  const data=Buffer.concat([Buffer.from(tag),bytes])
  return Buffer.concat([uint(bytes.length),data,uint(crc32(data))])
}
function color(channel){
  const line=Buffer.alloc(1+3*256)
  for(let i=0;i<256;i++)line[1+i*3+channel]=255
  return Buffer.concat([Buffer.from('89504e470d0a1a0a','hex'),
    chunk('IHDR',Buffer.concat([uint(256),uint(256),Buffer.from([8,2,0,0,0])])),
    chunk('IDAT',deflateSync(Buffer.concat(Array(256).fill(line)))),chunk('IEND',Buffer.alloc(0))])
}

const model=process.env.GSH_TEST_MODEL||'qwen2'
const names=['red','green','blue']
const packet=channel=>({system:'Name the color of the current image. Use one word.',
  task:'What color is the latest image?',budget:8,png:color(channel),
  grammar:'root ::= ("red" | "green" | "blue") "\\n"'})
if(process.env.GSH_TEST_THINK==='1')test('only a complete action leaves the thinking decoder, head vectors are finite',async t=>{
  const engine=await directWorker(model,t.signal,{fast:true,think:48,trace:true,adapter:process.env.GSH_TEST_LORA})
  try{
    await engine.read()
    let last=0
    for(const v of [0,1]){
      const r=await engine.read({...packet(v),action:true})
      assert.equal(r.reused,last)
      assert.equal(r.context,last+r.inputTokens+r.outputTokens)
      assert.ok(r.complete&&names.includes(r.answer))
      assert.equal(typeof r.thoughtClosed,'boolean')
      assert.ok(r.thoughtTokens<=48)
      const [head]=r.heads
      assert.equal(head.slot,'verb')
      const features=new Float32Array(head.hidden.buffer,head.hidden.byteOffset,head.hidden.length/4)
      assert.ok(features.length>0&&features.every(Number.isFinite))
      assert.equal(head.scores.find(x=>x[0]===head.chosen)[2],Math.max(...head.scores.map(x=>x[2])))
      last=r.context
    }
  }finally{await engine.close()}
})
test('visual continuation changes with the injected frame under the same prefix',async t=>{
  const engine=await directWorker(model,t.signal,{fast:true})
  const read=channel=>engine.read(packet(channel))
  try{
    t.diagnostic(JSON.stringify(await engine.read()))
    const seen=[]
    for(const second of [2,1]){
      await engine.read({reset:true})
      const a=await read(0),b=await read(second)
      t.diagnostic(JSON.stringify([a,b]))
      assert.equal(a.reused,0)
      assert.equal(b.reused,a.context)
      assert.equal(b.context,a.context+b.inputTokens+b.outputTokens)
      assert.ok(a.complete&&b.complete&&a.image&&b.image)
      seen.push(a.answer,b.answer)
    }
    assert.deepEqual(seen,[names[0],names[2],names[0],names[1]])
    await engine.read({reset:true})
    const anchor='Plan: report the color of the new image.'
    const fresh=i=>engine.read({...packet(i),anchor,cue:'Which color?'})
    const a=await fresh(0)
    assert.equal(a.prefixTokens,a.reused)
    assert.ok(a.reused>0&&a.complete&&a.answer==='red')
    const b=await engine.read({review:true,system:'Select a number.',task:'Choose 1.',
      budget:8,grammar:'root ::= ("0" | "1") "\\n"'})
    assert.ok(b.complete&&b.reused===0)
    await assert.rejects(read(0),/restore the plan/)
    const c=await fresh(2)
    const d=await fresh(0)
    assert.equal(c.answer,'blue')
    assert.equal(c.reused,a.reused)
    assert.equal(d.context,a.context)
    assert.equal(d.position,a.position)
    assert.equal(d.answer,a.answer)
    assert.equal(d.prefixTokens,undefined)
    const retained=await engine.read({...packet(1),anchor,retain:true,cue:'Which color?'})
    assert.equal(retained.reused,d.context)
    assert.equal(retained.reset,false)
    const isolated=await fresh(2)
    assert.equal(isolated.context,c.context)
    assert.equal(isolated.answer,c.answer)
    const changed=await engine.read({...packet(1),anchor:anchor+' Use the latest observation.',cue:'Which color?'})
    assert.ok(changed.prefixTokens>a.prefixTokens&&changed.answer==='green')
    t.diagnostic(JSON.stringify({prefix:a.prefixTokens,reused:c.reused,reviewUsed:b.reused,
      restoreMs:c.restoreMs,replanned:changed.prefixTokens}))
    const recent=(i,index)=>({text:'Screen #'+(index+1),png:color(i),result:'Observed.'})
    const multi={...packet(2),anchor:'Report the first color in chronological order.',
      system:'Name the color of the FIRST image, ignoring later colors.',
      task:'Screen #3',cue:'What color was Screen #1?',trail:[]}
    const first=await engine.read({...multi,png:color(0)})
    const second=await engine.read({...multi,png:color(1),retain:true})
    assert.equal(second.reused,first.context)
    assert.equal(second.reset,false)
    const choice=await engine.read({bookmark:true,task:'Pick a screen for later.',budget:8,
      grammar:'root ::= ("0" | "1") "\\n"'})
    assert.equal(choice.reused,second.context)
    assert.ok(choice.complete&&['0','1'].includes(choice.answer))
    await assert.rejects(read(0),/restore the plan/)
    const resumed=await engine.read({...multi,png:color(1),retain:true})
    assert.equal(resumed.reused,first.prefixTokens)
    assert.equal(resumed.reset,true)
    const isolatedReview=await engine.read({...packet(2),review:true,
      trail:[0,1].map(recent),task:'What is the latest color?'})
    assert.equal(isolatedReview.reused,0)
    assert.equal(isolatedReview.projectionHits,2)
    await assert.rejects(read(0),/restore the plan/)
    const outcomes=[]
    for(const sequence of [[0,1],[1,0]]){
      const reply=await engine.read({...multi,trail:sequence.map(recent)})
      t.diagnostic(JSON.stringify({sequence,reply}))
      assert.equal(reply.projectionHits,3)
      assert.equal(reply.reused,first.prefixTokens)
      assert.equal(reply.historyImages,2)
      outcomes.push({sequence,expected:names[sequence[0]],answer:reply.answer})
    }
    for(const {sequence,answer} of outcomes){
      await engine.read({reset:true})
      await read(2)
      const cold=await engine.read({...multi,trail:sequence.map(recent)})
      assert.equal(cold.projectionHits,0)
      assert.equal(cold.answer,answer)
    }
    // Keep the temporal reasoning result separate from cold/warm parity.
    t.diagnostic(JSON.stringify({orderAccuracy:outcomes.filter(x=>x.answer===x.expected).length,
      total:outcomes.length,outcomes}))
  }finally{await engine.close()}
})

// Identical observations, goals and constrained choices, independent of
// browser timing and of the different paths two agents might otherwise take.
if(process.env.GSH_COMPARE_CHAT==='1')test('paired timing on a fixed image stream',async t=>{
  const sequence=[0,2,1,1,0,2,0,1,0,2,1,2]
  const inputs=sequence.map(packet)
  for(const create of [directWorker,apiWorker]){
    const engine=await create(model,t.signal,{fast:true})
    const rows=[]
    try{
      const {backend}=await engine.read()
      for(const [i,input] of inputs.entries()){
        const start=performance.now()
        const r=await engine.read(create===directWorker?input:
          JSON.stringify({...input,png:input.png.toString('base64')}))
        const ms=Math.round(performance.now()-start)
        rows.push({ms,reused:r.reused,actual:r.answer.trim(),correct:r.complete&&r.answer.trim()===names[sequence[i]]})
      }
      const warm=rows.slice(2).map(x=>x.ms).sort((a,b)=>a-b)
      t.diagnostic(JSON.stringify({model,backend,correct:rows.filter(x=>x.correct).length,
        warmMedian:(warm[4]+warm[5])/2,rows}))
    }finally{await engine.close()}
  }
})
