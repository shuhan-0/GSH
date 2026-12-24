import {launchBrowser} from './virtual.mjs'
import assert from 'node:assert/strict'
const b=await launchBrowser()
try{
 const a=await b.open(),other=await b.open()
 const read=async(p,expression)=>(await p.call('Runtime.evaluate',{expression,returnByValue:true})).result.value
 const html=`<style>button{position:absolute;top:30%;width:25%;height:30%}#src{left:10%}#dest{right:10%}</style>
 <button id="src">File</button><button id="dest">Folder</button>
 <script>window.drops=0;window.held=false;window.releases=0
 src.onpointerdown=()=>held=true
 document.onpointerup=e=>{if(held&&e.target===dest)drops++;held=false;releases++}</script>`
 for(const p of [a,other])await read(p,'document.open();document.write('+JSON.stringify(html)+');document.close()')
 const items=await a.elements()
 const ref=items.find(x=>x.name==='File').ref,toRef=items.find(x=>x.name==='Folder').ref
 let count=0
 for(const [width,height,scale] of [[1280,800,1],[640,900,2],[1920,1080,1],[1280,800,2]]){
   await a.resize(width,height,scale)
   for(let i=0;i<20;i++){
     const args=i%2?{ref,toRef,track:i===1}:{x:.22,y:.45,toX:.78,toY:.45}
     const r=await a.act({op:'drag',...args,durationMs:110,hz:i%2?60:120})
     assert.equal(r.release,'sent')
     assert.deepEqual(await read(a,'[drops,held,releases]'),[++count,false,count])
   }
   console.log('PASS',width,height,scale,count)
 }
 const c=new AbortController()
 const task=a.act({op:'drag',ref,toRef,durationMs:1500},c.signal)
 for(let i=0;i<100&&!await read(a,'held');i++)await new Promise(r=>setTimeout(r,10))
 assert.equal(await read(a,'held'),true)
 await b.select(other.id)
 c.abort()
 const r=await task
 assert.equal(r.stopped,'cancelled')
 assert.equal(r.release,'sent')
 assert.deepEqual(await read(a,'[drops,held,releases]'),[80,false,81])
 assert.deepEqual(await read(other,'[drops,held,releases]'),[0,false,0])
 await assert.rejects(a.act({op:'drag',ref,toRef},AbortSignal.abort()))
 console.log('PASS cancel after down, page switch, other page untouched, pre-cancel')
}finally{await b.close()}
