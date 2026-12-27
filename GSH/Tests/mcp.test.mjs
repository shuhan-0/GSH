import test from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync} from 'node:child_process'
import {readFileSync} from 'node:fs'
import {fileURLToPath} from 'node:url'
const root=new URL('../../',import.meta.url)
function run(requests){
  const input=requests.map((q,id)=>JSON.stringify({jsonrpc:'2.0',id,...q})).join('\n')+'\n'
  const out=execFileSync(process.execPath,[fileURLToPath(new URL('GSH/mcp.mjs',root))],{input,encoding:'utf8',timeout:10000})
  return out.trim().split('\n').map(line=>JSON.parse(line)).sort((a,b)=>a.id-b.id).map(r=>r.result)
}
test('stdio discovery does not require native capture or local inference',()=>{
  const [init,list,status]=run([{method:'initialize',params:{protocolVersion:'2025-06-18'}},{method:'tools/list'},
    {method:'tools/call',params:{name:'vision',arguments:{action:'status'}}}])
  assert.equal(init.protocolVersion,'2025-06-18')
  assert.deepEqual(list.tools.map(t=>t.name),['vision','screen','gsh'])
  assert.deepEqual(JSON.parse(status.content[0].text),{connected:false})
})
test('reject invalid arguments before any connection',()=>{
  const calls=[['vision',{action:'connect'}],['screen',{commands:'click 0 0'}],
    ['gsh',{op:'press',name:'Search',ref:'@1'}],
    ['gsh',{op:'run',steps:[{op:'press',name:'Search'}],feedback:'context',until:[{role:'AXLink'}]}],
    ['vision',{action:'context',timeoutMs:3}],['vision',{action:'recall',snapshot:'x'}],
    ['screen',{dy:100}],['vision',{action:'context',until:[{role:'AXLink',contains:'Oslo'}]}]]
  const results=run(calls.map(([name,args])=>({method:'tools/call',params:{name,arguments:args}})))
  assert.deepEqual(results.map(r=>JSON.parse(r.content[0].text).error),[
    'source_required','invalid_arguments','invalid_target','invalid_until','until_required','snapshot_expired','connect_first','connect_first'])
})
test('macOS archive ships the Rust server and Studio without Node',()=>{
  const manifest=readFileSync(new URL('GSH/package-mac.py',root),'utf8')
  assert.match(manifest,/executables = \{main, 'gsh-mcp'\}/)
  assert.match(manifest,/MacOS\/GSHInspector/)
  assert.doesNotMatch(manifest,/\.mjs/)
})
