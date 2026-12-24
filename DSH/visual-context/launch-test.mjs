import assert from 'node:assert/strict'
import {launch} from './plugin.mjs'
import {PassThrough} from 'node:stream'
import {EventEmitter} from 'node:events'
const args=[]
const start=(file,argv)=>{
  args.push(argv)
  const child=Object.assign(new EventEmitter(),{stdin:new PassThrough(),stdout:new PassThrough()})
  child.stdin.once('data',b=>{assert.equal(b.toString(),'test-token\n');child.stdout.write('READY test\n')})
  return child
}
const run=(source,ctx={})=>launch(ctx,{},'test','mock','test-token',new AbortController().signal,start,source)
for(const id of [5,6]){
  const spec='window:'+id+':42'
  await run({spec,window:id})
  assert.deepEqual(args.at(-1),['--dsh-share','--isolated','--source='+spec])
}
await run()
assert.deepEqual(args.at(-1),['--dsh-share'])
await assert.rejects(run({display:2,spec:'display:2'},{get:()=>({ask:async()=>({})})}),/sharing_declined/)
assert.equal(args.length,3)
console.log('PASS direct window launch without questions, explicit picker, desktop decline')
