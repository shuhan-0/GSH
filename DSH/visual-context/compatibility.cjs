// Run with ELECTRON_RUN_AS_NODE=1 using the installed DSH executable.
// The host's own version check and real plugin entry point, without a live profile.
const fs=require('node:fs'),path=require('node:path'),assert=require('node:assert/strict')
const {pathToFileURL}=require('node:url')
async function run(){
  const root='/Applications/DeepSeek Harness.app/Contents/Resources/app.asar/dsh/node_modules/@deepseek-ai'
  const load=name=>import(pathToFileURL(path.join(root,name,'lib/index.js')).href)
  const {evaluatePluginCompatibility,getDshRuntimeVersion}=await load('dsh-app-boot')
  const dir=path.resolve(process.argv[2]||__dirname)
  const manifest=JSON.parse(fs.readFileSync(path.join(dir,'package.json')))
  const version=getDshRuntimeVersion()
  const old={...manifest,version:"0.7.5",peerDependencies:{"@deepseek-ai/dsh-llm":"0.3.0-rc.2","@deepseek-ai/dsh-tools":"0.3.0-rc.2"}}
  assert(evaluatePluginCompatibility(old,{},'0.3.0-rc.3'))
  for(const v of [version,"0.3.0-rc.2","0.3.0-rc.3","0.3.0","0.4.0-rc.1"])
    assert.equal(evaluatePluginCompatibility(manifest,{},v),undefined)
  assert.equal(evaluatePluginCompatibility(manifest),undefined)
  console.log("PASS DSH host compatibility",version,manifest.version)
  const entry=await import(pathToFileURL(path.join(dir,'index.mjs')).href)
  const {Context}=await load('cordis')
  const {LlmRuntime}=await load('dsh-llm')
  const {LocalAttachmentStore}=await load('dsh-attachment-local')
  const ctx=new Context(),tools=new Map()
  new LlmRuntime(ctx)
  new LocalAttachmentStore(ctx,{dshHome:process.argv[3]})
  ctx.reflect.provide('tools',{register:t=>tools.set(t.name,t)})
  await entry.apply(ctx)
  assert.deepEqual([...tools.keys()].sort(),['gsh','hand','vision'])
  const status=JSON.parse(await tools.get('vision').execute({action:'status'},{agent:{session:{id:'isolated-check'},options:{}}}))
  assert.equal(status.pluginVersion,manifest.version)
  await assert.rejects(entry.apply({}),/tools.register/)
  console.log("PASS entry, vision, hand, capability diagnostics")
  await ctx.dispose?.()
}
run().catch(e=>{console.error(e);process.exitCode=1})
