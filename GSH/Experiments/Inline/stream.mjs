// Public experimental text observer. Explicitly pick fields so even a
// mistakenly forwarded execution config cannot turn echoed text into input.
import {fixtureStream} from './fixture-stream.mjs'
export {ticket,decode} from './fixture-stream.mjs'
export function observe({tag,view,signal}={}){
  return fixtureStream({tag,view,signal,mode:'shadow'})
}
