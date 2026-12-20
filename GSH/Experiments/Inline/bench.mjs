// Fixed local fixture only. No model, host plugin, credentials or user pages.
import {launchBrowser} from '../../../DSH/visual-context/virtual.mjs'
import {fixtureStream} from './fixture-stream.mjs'
import {setTimeout as sleep} from 'node:timers/promises'
import assert from 'node:assert/strict'
import {writeFile} from 'node:fs/promises'
const browser=await launchBrowser()
try{
  const page=await browser.open()
  const js=async expression=>(await page.call('Runtime.evaluate',{expression,returnByValue:true})).result.value
  await js(`document.body.innerHTML='<button style="position:absolute;inset:20% 25% 50%">click</button><input style="position:absolute;top:65%;left:25%;width:50%;height:10%">'
    const button=document.querySelector('button'), field=document.querySelector('input')
    button.onclick=()=>{window.count++;window.first=performance.now()-window.t}
    field.oninput=()=>{window.last=performance.now()-window.t}`)
  const runs=[]
  for(let i=-1;i<10;i++)for(const tail of [0,150,500])for(const mode of (i%2?['early','settled']:['settled','early'])){
    const controller=new AbortController()
    const stream=fixtureStream({mode,step:'trial',signal:controller.signal,executor:async(op,signal)=>{
      if(browser.page!==page)throw Error('changed')
      return page.act(op,signal)
    }})
    await js('window.count=0;window.first=null;window.last=null;field.value="";window.t=performance.now()')
    const start=performance.now()
    const emit=text=>stream.push({type:'text-delta',index:0,text})
    emit('本地实验\n@'+stream.tag+'+ C500,350\n')
    if(tail)await sleep(tail/2)
    emit('@'+stream.tag+'+ C500,700 T"中文🎯"\n')
    if(tail)await sleep(tail/2)
    emit('结束。')
    const finish=performance.now()-start
    stream.push({type:'finish',reason:{kind:'stop'}})
    const result=await stream.end()
    const end=performance.now()-start
    assert.equal(result.reason,undefined)
    const [count,value,first,last]=await js('[window.count,field.value,window.first,window.last]')
    assert.equal(count,1);assert.equal(value,'中文🎯');assert.ok(first>=0&&last>=first)
    if(i>=0)runs.push({i,mode,tail,first,last,finish,end})
  }
  const median=values=>{const a=values.sort((x,y)=>x-y);return +((a[4]+a[5])/2).toFixed(1)}
  for(const tail of [0,150,500])for(const mode of ['settled','early']){
    const rows=runs.filter(r=>r.mode===mode&&r.tail===tail)
    console.log(tail,mode,...['first','last','finish','end'].map(k=>median(rows.map(r=>r[k]))))
  }
  await writeFile(new URL('./results.json',import.meta.url),JSON.stringify(runs,null,2)+'\n')
}finally{await browser.close()}
