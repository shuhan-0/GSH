import {compile,runHand} from './hand.mjs'
import assert from 'node:assert/strict'
const signal=new AbortController().signal
assert.deepEqual(compile('click 220,808\nmove 20, 30'),compile('click 220 808\nmove 20 30'))
assert.equal(compile('type 220,808')[0].text,'220,808')
let rect=null
const c={binding:{view:()=>rect,crop:r=>rect=r}}
const calls=[]
async function call(q){
  if(q.op==='hand-status')return {granted:true,desktop:true,autoTarget:false,window:19}
  if(q.op==='windows')return {display:[-1000,100,1000,500],windows:[{window:19,bounds:[-800,200,500,250]}]}
  calls.push(q)
  return {result:'dispatched'}
}
const run=s=>runHand(c,s,signal,call)
assert.deepEqual(await run('zoom 200 200 700 700'),{ok:true})
assert.deepEqual(await run('click 500 500\nmove 0 0\nscroll -250\nkey enter\ntype "中 文"\ndrag 200 200 800 800\nfull'),{ok:true,result:'dispatched'})
assert.deepEqual([calls[0].x,calls[0].y,calls[0].desktop],[.45,.45,true])
assert.deepEqual([calls[1].x,calls[1].y,calls[2].delta],[.2,.2,-250])
assert.equal(calls[3].key,'enter')
assert.equal(calls[4].text,'中 文')
assert.equal(calls[5].window,19)
assert.deepEqual(calls[5].steps.map(s=>s.x==null?s:{...s,x:+s.x.toFixed(8),y:+s.y.toFixed(8)}),[{op:'down',x:.2,y:.2},{op:'move',x:.8,y:.8,ms:420},{op:'up'}])
assert.equal(rect,null)
assert.equal(new Set(calls.map(c=>c.action_id)).size,6)
assert.equal((await run("click 12 10\ndrag 2 3 4")).line,2)
assert.equal(calls.length,6)
assert.equal((await run("drag 400 400 990 990")).error,"drag_outside_window")
assert.equal((await run("zoom 1 1 2 2\nclick 2 3")).error,"view_change_must_be_last")
assert.equal((await run("click 1001 5")).error,"point_outside_view")
assert.equal(compile('type "first\\nsecond"')[0].text,"first\nsecond")
assert.equal(compile('scroll 20 30 -2')[0].x,.02)
const abort=new AbortController()
const pending=runHand(c,"wait 2000\nclick 100 200",abort.signal,call)
abort.abort()
assert.equal((await pending).ok,false)
assert.equal(calls.length,6)
console.log("PASS hand view mapping, desktop drag, IDs, syntax, cancellation")

let refreshes=0
c.binding.refresh=()=>refreshes++
const requests=[]
const act=(after,mode='changed')=>runHand(c,'click 500 500 mouse',signal,async q=>{
  requests.push(q)
  if(q.op==='hand-status')return {granted:true}
  if(q.op==='subscribe')return {subscription:'s'}
  if(q.op==='next')return mode==='invalid'?{}:{cursor:mode==='changed'?1:0}
  if(q.op==='click')return {result:mode==='fail'?'refused':'dispatched',via:q.via}
},after)
rect=[.25,0,.25,.5]
assert.equal((await act('zoom 600 0 500 800')).error,'invalid_zoom')
assert.equal(requests.length,0)
const result=await act('zoom 0 0 500 800')
assert.deepEqual(requests.map(q=>q.op),['hand-status','subscribe','click','next','unsubscribe'])
assert.deepEqual([requests[2].x,requests[2].y,result.clickVia,result.observation],[.375,.25,'mouse','pixels_changed'])
assert.deepEqual(requests[1].rect,[0,0,.5,.8])
assert.deepEqual(rect,requests[1].rect)
assert.equal((await act('full','fail')).ok,false)
assert.equal(requests.at(-1).op,'unsubscribe')
assert.deepEqual(rect,[0,0,.5,.8])
const quiet=await act('same','quiet')
assert.deepEqual([quiet.result,quiet.observation],['dispatched','pixels_unchanged'])
assert.equal((await act('same','invalid')).observation,'unavailable')
await act('full')
assert.equal(rect,null)
assert.equal(refreshes,4)
console.log('PASS post-action view, changed, unchanged, unavailable and failed dispatch cleanup')
