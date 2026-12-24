// Measures local tool entry -> next DSH adapter entry. Only a disposable about:blank.
const assert=require('node:assert/strict')
const fs=require('node:fs')
const now=()=>performance.now()
module.exports=async({browser,control,step,adapter,ctx,tools,options,signal})=>{
 const page=browser.page
 const evaluate=async expression=>(await page.call('Runtime.evaluate',{expression,returnByValue:true})).result.value
 const rows=[]
 let row
 const wrap=(target,key,metric,after)=>{
   const original=target[key].bind(target)
   target[key]=async(...args)=>{
     const t=now(),v=await original(...args)
     if(row){row[metric]=(row[metric]||0)+now()-t;after?.(v)}
     return v
   }
 }
 wrap(page,'capture','capture',v=>{row.size=v.imageSize;row.bytes=v.png.length;row.hash=v.imageID})
 wrap(page,'act','act',v=>{row.observe=v.timing.observeMs;row.dispatch=v.timing.dispatchMs;row.first=v.firstChangeMs})
 wrap(ctx.attachments,'saveImage','store')
 const hand=async commands=>{
   const res=JSON.parse(await tools.get('hand').execute({commands},{agent:{session:{id:'test'},options},signal}))
   assert.equal(res.ok,true,JSON.stringify(res))
 }
 const compare=process.argv.includes('--scroll-check')
 const cases=compare?[['scroll',1280,800],['scroll',1280,800,true]]:[['click',1280,800],['scroll',1280,800],['click',3840,2160],['crop',3840,2160],['overview',3840,2160],['batch',1280,800]]
 for(const [kind,w,h,late=false] of cases){
   await control('resize',{width:w,height:h})
   assert.equal(await evaluate(`(()=>{
     document.documentElement.style.cssText='scroll-behavior:auto'
     document.body.style.cssText='margin:0;font:18px sans-serif;overflow-anchor:none'
     document.body.innerHTML=Array.from({length:240},(_,i)=>'<div style="height:72px;background:hsl('+i*13+' 52% 92%);padding:12px">'+i+' • GSH Review · 用户界面测试 '+('   '+i+'   ').repeat(10)+'</div>').join('')+'<div id="badge" style="position:fixed;inset:42% 40%;font-size:48px;color:white"></div>'
     window.count=0;document.body.onclick=()=>{count++;badge.style.background=count%2?'blue':'green';badge.textContent=count}
     window.onscroll=null;scrollTo(0,0);return true
   })()`),true)
   if(late)await evaluate("window.onscroll=()=>{const y=scrollY;setTimeout(()=>badge.textContent=y,55)}")
   const crop={x:.375,y:.375,width:.25,height:.25}
   if(kind==='crop')await control('crop',crop)
   await step(1)
   const n=kind==='overview'?20:30
   let prior
   for(let i=-3;i<n;i++){
     const scroll=kind==='scroll',batch=kind==='batch',overview=kind==='overview'
     const commands=scroll?'scroll -320':batch?'click 500 500\nclick 500 500\nclick 500 500':'click 500 500'
     row={kind,w,i,late}
     const start=now()
     await hand(commands)
     if(overview)await control('crop',{...crop,overview:true})
     row.hand=now()-start
     await step(overview?2:1)
     row.total=adapter.arrival-start
     row.rest=row.total-row.hand-row.capture-(row.store||0)
     const state=await evaluate('[scrollY,count]')
     if(scroll)assert.ok(state[0]>(prior?.scroll??-1))
     else assert.equal(state[1],(i+4)*(batch?3:1))
     row.scroll=state[0]
     assert.notEqual(row.hash,prior?.hash)
     if(compare){
       await new Promise(r=>setTimeout(r,130))
       const measured=row
       row=null
       const stable=await page.capture(null,1024)
       measured.mismatch=stable.imageID!==measured.hash
       measured.finalY=await evaluate('scrollY')
       row=measured
     }
     if(i>=0)rows.push(row)
     prior=row;row=null
   }
   const group=rows.slice(-n)
   const stats={}
   for(const key of ['hand','observe','capture','store','rest','total','bytes']){
     const values=group.map(r=>r[key]??0).sort((a,b)=>a-b)
     stats[key]=[.5,.95].map(p=>+values[Math.ceil(n*p)-1].toFixed(2))
   }
   console.log(kind,w,n,late,"mismatches",group.filter(r=>r.mismatch).length,JSON.stringify(stats))
   fs.writeFileSync(process.argv[2]+'/latency.json',JSON.stringify(rows,null,2))
 }
 await control('disconnect')
}
