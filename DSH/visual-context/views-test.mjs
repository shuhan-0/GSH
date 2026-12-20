import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {pathToFileURL} from 'node:url'
import {resolve} from 'node:path'
const dir=resolve(process.argv[2]??'.')
const {bindTail}=await import(pathToFileURL(dir+'/tail.mjs'))
const {compile}=await import(pathToFileURL(dir+'/hand.mjs'))
const args={sessionId:'test',model:'test',provider:'mock'}
let suspended=false,seq=1,epoch=1,actionSeq=0,geometry=1,clock=0,gap=false,rect=[600,0,32,32],png='same',race=false
const seen=[],stored=[]
const config={...args,session:'native',agentSession:'test',path:'unused',now:()=>clock,
  store:{async saveImage({name,data}){stored.push(name);return {name,data}}},
  read:async(_,q)=>{
    const version='v'+seq
    seen.push(q.op)
    if(q.op==='status')return {session:'native',suspended,active:!suspended,size:[1000,600],vision:{version},seq,actionSeq,content:seq,captureEpoch:epoch}
    if(q.op==='events')return {seq,gap,events:[{seq,kind:'change',content:seq,pixels:rect,version}]}
    if(q.op==='image')return {session:'native',version:race&&!q.rect?'expired':version,png:Buffer.from(q.rect?png:'wide'),
      geometry,size:[1000,600],pixels:q.rect?[0,0,500,300]:[0,0,1000,600],imageSize:[500,300],captureEpoch:epoch}
    throw Error('unknown')
  }}
const b=bindTail(config),area=[0,0,.5,.5]
async function sample(expect){
  clock+=1010
  const frame=await b.sample(args)
  assert.equal(!!frame,expect)
  frame?.begin();frame?.commit()
  return frame
}
b.crop(area)
await sample(true)
for(let i=0;i<20;i++){seq++;await sample(false)}
assert.equal(b.stats.outside,20)
assert.equal(seen.filter(x=>x==='image').length,1)
gap=true;seq++;await sample(false)
assert.equal(b.stats.identical,1)
gap=false;seq+=2;await sample(false)
assert.equal(b.stats.identical,2)
rect=[499,0,32,32];seq++;png='new';await sample(true)
seq++;geometry++;await sample(true)
epoch++;clock-=1000;await sample(true)
b.refresh();await sample(true)
b.crop(area,true)
let pair=await sample(true)
assert.equal(pair.contextImage.name,'overview.png')
assert.equal(b.status().remaining,13)
assert.equal(b.status().overviewPending,false)
assert.equal(compile('click 500 500',b.view())[0].x,.25)
b.refresh();assert.equal((await sample(true)).contextImage,undefined)
race=true;b.crop(area,true);assert.equal((await sample(true)).contextImage,undefined)
assert.equal(b.stats.overviewFailures,1)
const limited=bindTail({...config,limit:1})
assert.throws(()=>limited.crop(area,true),/two_images_required/)
const input=readFileSync(new URL('./fixture.png',import.meta.url))
const w=input.readUInt32BE(16),h=input.readUInt32BE(20)
const page={id:'p',seq:1,async capture(){return {size:[w,h],imageSize:[w,h],pixels:[0,0,w,h],png:input,version:'v'}}}
const virtual=bindTail({...config,virtual:{page}})
virtual.crop(area,true)
pair=await virtual.sample(args)
assert.equal(pair.contextImage?.data.readUInt32BE(16),512)
assert.equal(pair.attachment.data.readUInt32BE(16),Math.ceil(w/2))
assert.equal(pair.attachment.data.readUInt32BE(20),Math.ceil(h/2))
pair.begin();pair.commit()
assert.equal(virtual.view()[2],Math.ceil(w/2)/w)
console.log('PASS native events, gaps, epoch, geometry, overview race, budget, real PNG split & coordinates')

suspended=true
await assert.rejects(b.sample(args),/suspended/)
assert.equal(b.status().live,true)
assert.equal(b.raw(),null)
suspended=false;epoch++
await sample(true)
console.log('PASS temporary suspension clears cached image, next epoch refreshes in place')
