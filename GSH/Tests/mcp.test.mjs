import test from 'node:test'
import assert from 'node:assert/strict'
import {rpc} from './rpc.mjs'
import {copyFileSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, utimesSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {dirname,join} from 'node:path'
import {fileURLToPath} from 'node:url'
const root=new URL('../../',import.meta.url)
const binary=process.env.GSH_MCP_BIN??fileURLToPath(new URL('build/windows/gsh-mcp.exe',root))
test('Windows publication keeps the host pipe open and refreshes the idle worker',{
  skip:process.platform!=='win32'||!existsSync(binary)
},async()=>{
  const dir=mkdtempSync(join(tmpdir(),'gsh-publish-'))
  const exe=join(dir,'gsh-mcp.exe')
  const notices=[]
  let client
  try {
    copyFileSync(binary,exe)
    client=rpc(exe,[],method=>notices.push(method))
    await client.request('initialize',{protocolVersion:'2025-06-18'})
    client.notify('notifications/initialized',{})
    await client.request('ping')
    renameSync(exe,exe+'.old')
    copyFileSync(binary,exe)
    utimesSync(exe,1000000000,1000000000)
    await client.request('ping')
    assert.deepEqual(notices,['notifications/tools/list_changed'])
    const reply=await client.request('tools/call',{name:'vision',arguments:{action:'status'}},10000)
    assert.equal(JSON.parse(reply.content[0].text).connected,false)
  } finally {
    await client?.close()
    rmSync(dir,{recursive:true,force:true,maxRetries:3})
  }
})
test('video requires matching stdio and host capabilities and preserves the tool contract',{
  skip:process.platform!=='win32'||!existsSync(binary)
},async()=>{
  const video={version:1,encoding:'rgb24',maxEdge:320}
  const jpeg={...video,encoding:'jpeg',quality:85,subsampling:'4:4:4'}
  const av1={...video,encoding:'av1',format:'obu-stream'}
  let baseline
  for(const [live,request,accepted] of [
    [true,undefined,false], [false,video,false],
    [true,{...video,version:2},false], [true,video,true],
    [true,{...jpeg,quality:101},false], [true,jpeg,true],
    [true,{...av1,format:'ivf'},false],
    [true,av1,existsSync(join(dirname(binary),'gsh-av1.exe'))]
  ]){
    const client=rpc(binary,live?['--live-stream']:[])
    try {
      const init=await client.request('initialize',{protocolVersion:'2025-06-18',
        capabilities:request?{experimental:{'gsh/video':request}}:{}})
      assert.deepEqual(init.capabilities.experimental?.['gsh/video'],
        accepted?{...request,maxFps:10,fallback:'notifications/gsh/frame'}:undefined)
      client.notify('notifications/initialized',{})
      const list=await client.request('tools/list',{})
      baseline??=list
      assert.deepEqual(list,baseline)
    } finally { await client.close() }
  }
})
test('stdio discovery and validation use the shipped tool contract',async()=>{
  const client=rpc(process.execPath,[fileURLToPath(new URL('GSH/mcp.mjs',root))])
  try {
    const init=await client.request('initialize',{protocolVersion:'2025-06-18'})
    assert.equal(init.protocolVersion,'2025-06-18')
    const list=await client.request('tools/list',{})
    const names=['vision','screen','control']
    if(process.platform==='win32')names.push('annotate')
    assert.deepEqual(list.tools.map(t=>t.name).sort(),names.sort())
    const call=async(name,args)=>JSON.parse((await client.request('tools/call',{name,arguments:args})).content[0].text)
    assert.equal((await call('vision',{action:'status'})).connected,false)
    for(const [tool,args] of [
      ['screen',{commands:'click 0 0'}],['screen',{dy:100}],
      ['control',{op:'run',steps:[{op:'press',name:'Search'}]}],
      ['control',{op:'press',name:'Search',feedback:'context'}]
    ]) assert.ok((await call(tool,args)).error.startsWith('invalid_'))
    assert.equal((await call('screen',{op:'scroll',dy:100})).error,'connect_first')
    assert.equal((await call('vision',{action:'recall',snapshot:'x'})).error,'connect_first')
  }finally{await client.close()}
})
test('macOS archive ships the Rust server and Studio without Node',()=>{
  const manifest=readFileSync(new URL('GSH/package-mac.py',root),'utf8')
  assert.match(manifest,/executables = \{main, 'gsh-mcp'\}/)
  assert.match(manifest,/MacOS\/GSHInspector/)
  assert.doesNotMatch(manifest,/\.mjs/)
})
