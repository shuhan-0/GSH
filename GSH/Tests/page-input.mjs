// Windows, opt-in. Exercise the shipping MCP over stdio against a local form.
import {createServer} from 'node:http'
import {once} from 'node:events'
import {resolve} from 'node:path'
import assert from 'node:assert/strict'
import {rpc} from './rpc.mjs'

const submissions=[]
const server=createServer((req,res)=>{
  if(req.url.startsWith('/ok?'))submissions.push(req.url)
  const title=req.url==='/one'?'Page One':'Page Two'
  res.setHeader('Content-Type','text/html; charset=utf-8')
  if(req.url==='/many'){
    res.end('<title>Many</title><style>main{display:grid;grid-template-columns:repeat(30,24px)}button{height:20px}</style>'+
      '<button aria-label="'+'x'.repeat(3000)+'">A</button><main>'+
      Array.from({length:540},(_,i)=>'<button aria-label="Cell '+i+'">'+i+'</button>').join('')+'</main>')
    return
  }
  res.end('<title>'+title+'</title><h1>'+title+'</h1><form action="/ok"><input name="q" aria-label="Search" value="old" style="position:fixed;left:15%;top:25%;width:70%;height:50%"></form>')
})
server.listen(0,'127.0.0.1')
await once(server,'listening')
const url='http://127.0.0.1:'+server.address().port
const client=rpc(resolve(process.env.GSH_MCP_BIN??process.argv[2]??'build/windows/gsh-mcp.exe'),[])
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
  const two=await call('vision',{action:'browser',url:url+'/two'})
  assert.equal(two.reused,true)
  assert.equal(one.pid,two.pid)
  assert.equal(one.window,two.window)
  const back=await call('screen',{key:'back',waitMs:700})
  const page=await call('vision',{action:'context',document:true,feedback:'image'})
  assert.match(JSON.stringify(page),/Page One/)
  assert.ok(page.context.snapshot&&page.imageID)
  const combined=await call('vision',{action:'context',document:true,feedback:'both',filter:{contains:'Search'}})
  assert.ok(combined.context.snapshot&&combined.imageID&&combined.items.some(i=>i.ref))
  const view=await call('vision',{action:'view',document:true,feedback:'both',filter:{role:'AXTextField',contains:'Search'}})
  assert.ok(view.imageID&&view.items[0].ref)
  const inputs=await call('vision',{action:'elements',document:true,feedback:'image',filter:{role:'AXTextField'}})
  assert.ok(inputs.imageID&&inputs.items[0].ref)
  await call('gsh',{op:'set',name:'Search',text:'x'.repeat(70000),feedback:'context'})
  const [w,h]=back.imageSize
  const sent=await call('screen',{x:Math.floor(w/2),y:Math.floor(h/2),text:'22 419',replace:true,key:'enter',waitMs:700})
  assert.deepEqual(sent.lastClickPixel,[Math.floor(w/2),Math.floor(h/2)])
  assert.deepEqual(submissions,['/ok?q=22+419'])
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
  const ambiguous=await client.request('tools/call',{name:'gsh',arguments:{op:'press',contains:'Cell 53'}})
  const rejected=JSON.parse(ambiguous.content[0].text)
  assert.equal(rejected.error,'ambiguous_element')
  assert.equal(rejected.done,0)
  assert.equal(rejected.matches.length,11)
  assert.equal(rejected.matches.at(-1).ref,last.ref)
  await call('gsh',{op:'press',ref:last.ref})
  await call('gsh',{op:'press',role:'button',contains:'ell 539'})
  const clicked=await call('screen',{x:Math.floor(w*.22),y:Math.floor(h*.808),waitMs:0})
  assert.deepEqual(clicked.lastClickPixel,[Math.floor(w*.22),Math.floor(h*.808)])
  const status=await call('vision',{action:'status'})
  assert.equal(status.foreground,false)
  console.log('PASS: window reuse, history, click coordinates, long input, single submit, large control tree, live refs and unique substring.')
}finally{
  await client.close()
  server.close()
}
