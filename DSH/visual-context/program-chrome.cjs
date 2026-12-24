const assert=require('node:assert/strict')
module.exports=async({browser,control,step,ctx,tools,options,signal,requests,load,adapter})=>{
 const agent={session:{id:'test'},options}
 const tool=tools.get('gsh')
 const {renderToolsSdk}=await load('dsh-tool-registry-ptc')
 const sdk=renderToolsSdk([{name:'gsh',description:tool.description,parameters:tool.parameters,output:tool.output.schema}])
 assert.match(sdk,/gsh: \{/)
 const {validateJsonSchemaValue}=await load('dsh-tools')
 const gsh=async a=>{
   const r=await tool.execute(a,{agent,signal})
   assert.equal(r.ok,true,JSON.stringify(r))
   assert.deepEqual(validateJsonSchemaValue(tool.output.schema,r,""),[])
   return r
 }
 const evaluate=async expression=>(await browser.page.call('Runtime.evaluate',{expression,returnByValue:true})).result.value
 await evaluate(`document.body.innerHTML='<button onclick="this.textContent=++window.n">0</button><button id="popup" onclick="window.dismissed++;this.hidden=true">Dismiss test</button>';window.n=0;window.dismissed=0`)
 const selector={role:'button',name:'Dismiss test'}
 const result=await gsh({op:'elements',bounds:true})
 assert.ok(result.items.find(x=>x.name===selector.name))
 const img=await gsh({op:'frame'})
 assert.equal(img.image.type,'image')
 assert.ok(img.image.attachment.attachmentId)
 assert.equal(tool.output.render({op:"frame"},img).at(-1).type,"image")
 await gsh({op:'save',name:'dismiss',when:selector})
 await step(1)
 const note=()=>requests.at(-1).messages.at(-1).content[0].text
 assert.match(note(),/"runs":1/)
 assert.equal(await evaluate('dismissed'),1)
 await step(0)
 assert.match(note(),/dismiss/)
 await evaluate('popup.hidden=false')
 await step(0)
 assert.equal(await evaluate('dismissed'),2)
 const first=result.items.find(x=>x.name==='0')
 const [x,y,w,h]=first.bounds
 const commands='click '+Math.round((x+w/2)/1280*1000)+' '+Math.round((y+h/2)/800*1000)
 await gsh({op:'save',name:'count',steps:[{op:'hand',commands}]})
 await gsh({op:'run',name:'count',repeat:3})
 assert.equal(await evaluate('window.n'),3)
 await step(1)
 await evaluate('setTimeout(()=>popup.hidden=false,60)')
 assert.equal((await gsh({op:'watch',ms:1500})).done,1)
 assert.equal(await evaluate('dismissed'),3)
 ctx.emit('agent/status',{agent,status:'idle'})
 assert.deepEqual((await gsh({op:'list'})).presets,[])
 await evaluate('popup.hidden=false')
 await control('refresh')
 await step(1)
 assert.equal(await evaluate('dismissed'),3)
 await evaluate('popup.hidden=true')
 await gsh({op:'save',name:'stream-dismiss',when:selector,duringStream:true})
 adapter.duringStream=async()=>{
   await evaluate('popup.hidden=false')
   for(let i=0;i<50&&await evaluate('dismissed')<4;i++)await new Promise(r=>setTimeout(r,20))
   assert.equal(await evaluate('dismissed'),4)
 }
 await control('refresh')
 await step(1)
 adapter.duringStream=null
 await evaluate('popup.hidden=false')
 await new Promise(r=>setTimeout(r,150))
 assert.equal(await evaluate('dismissed'),4)
 const rule=(await gsh({op:'list'})).presets[0]
 assert.equal(rule.runs,1)
 console.log('PASS virtual DOM triggered during pending DSH stream, listener detached at finish')
 await control('disconnect')
 console.log('PASS DSH typed SDK, frame, elements, preset repeat, auto dismiss twice, text-only note, idle cleanup')
}
