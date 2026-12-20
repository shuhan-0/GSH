import {pathToFileURL} from 'node:url'
async function host(name) {
  try { return await import('@deepseek-ai/'+name) }
  catch (error) {
    if (error.code!=='ERR_MODULE_NOT_FOUND' || !process.versions.electron) throw error
    const root=process.resourcesPath+'/app.asar/dsh/node_modules/@deepseek-ai/'
    return import(pathToFileURL(root+name+'/lib/index.js').href)
  }
}
import {install} from './plugin.mjs'
export const name='gsh-visual-context'
export const inject=['llm','tools','attachments']
export async function apply(ctx){
  const [{createUserMessage,isAgentLoopRequest},{defineTool}]=await Promise.all([host("dsh-llm"),host("dsh-tools")])
  const required = {
    createUserMessage, isAgentLoopRequest, defineTool,
    "tools.register": ctx.tools?.register,
    "llm.prepareCall": ctx.llm?.prepareCall,
    "llm.resolveModelInfo": ctx.llm?.resolveModelInfo,
    "attachments.saveImage": ctx.attachments?.saveImage,
    "ctx.on": ctx.on, "ctx.effect": ctx.effect
  }
  const missing = Object.keys(required).filter(name=>typeof required[name]!=="function")
  if(missing.length)throw Error("GSH 缺少 DSH 接口 "+missing.join(", "))
  install(ctx,{createUserMessage,isAgentLoopRequest,defineTool})
}
