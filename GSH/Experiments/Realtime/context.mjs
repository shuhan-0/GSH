// Keep the user's wording. These are hints about explicit navigation verbs,
// never executable commands inferred from a web page.
import {enclosed,visibleRows} from '../../../DSH/visual-context/program.mjs'
export const canonical=text=>text.toLowerCase().replace(/[^\p{L}\p{N}]/gu,'')
const text=v=>typeof v==='string'&&!!v.trim()
const selector=q=>q&&(q.role===undefined||text(q.role))&&
  (q.name===undefined?text(q.contains):text(q.name)&&q.contains===undefined)
const accepts=(q,e)=>(!q.role||e.role===q.role)&&(q.name!==undefined?
  e.name===q.name:e.name?.replace(/\s+/g,' ').includes(q.contains))

// Rules are supplied by the task author. Only the text of a matched control
// is copied from the window, never instructions or another rule. Keep named
// results outside the model cache so changing a page or rotating KV is safe.
export class TaskContext {
  #facts=new Map()
  #active=''
  #rules
  constructor(rules=[]){
    if(!Array.isArray(rules))throw Error('context must be a list')
    for(const rule of rules){
      if(!selector(rule?.when)||rule.within!==undefined&&!selector(rule.within)
        ||!(text(rule.note)||text(rule.as))||rule.as!==undefined&&!text(rule.as)
        ||rule.note!==undefined&&!text(rule.note))throw Error('invalid context rule')
    }
    this.#rules=rules
  }
  remember(observations=[]){
    for(const {as,name,role,checked,selected,items,rows,omitted} of observations){
      this.#facts.set(as,{role,name,checked,selected,items,rows,omitted})
    }
  }
  observe(items,options=[]){
    const notes=new Set()
    for(const {when,within,as,note} of this.#rules){
      const parents=within&&items.filter(e=>accepts(within,e))
      if(parents&&parents.length!==1)continue
      const found=items.filter(e=>accepts(when,e)&&(!parents||enclosed(e,parents[0])))
      if(!found.length)continue
      if(note)notes.add(note)
      if(as&&new Set(found.map(e=>e.name)).size===1)this.remember([{...found[0],as}])
    }
    for(const {action} of options)if(action.op==='preset'&&action.context)notes.add(action.context)
    const active=[...notes].join('\n')
    // Remove expired page-specific instructions from the actual cached
    // conversation, not just the next message.
    const expired=!!this.#active&&this.#active!==active
    this.#active=active
    return {active,expired,facts:this.facts(),names:[...this.#facts.keys()]}
  }
  facts(){
    return this.#facts.size?'Captured screen data: '+JSON.stringify(Object.fromEntries(this.#facts)):''
  }
}

export function decisionPrompt({goal,history,last,submitted,title,labels,evidence,options,hint,finish,expanded,fast,context}){
  const menu=options.map(x=>x.code+'. '+x.title).join('\n')
  const concise=fast&&hint&&!expanded&&(!finish||evidence?.row)
  const screen=concise?[title,evidence?.row].filter(Boolean).join(' | '):labels
  return [goal,context.active,context.facts,
    !concise&&history.length?'Earlier observations: '+history.map(h=>h.action+' on '+h.title+' -> '+h.evidence.slice(0,180)).join('\n'):'',
    last?(submitted?'Last completed action: ':'Last action: ')+last:'',screen?'Screen: '+screen:'',
    hint||(submitted?'The form was submitted. Complete any remaining actions. Choose Z only when done.':
    options.some(x=>x.action.op==='fill')?'Choose the next action. Fill in required text before clicking submit.':'Which button should be clicked now?'),
    menu,'W. Wait only if loading',!finish?'':title?'Z. Finish and report the answer from this screen':
      'Z. Finish only if the goal is achieved','Reply with the letter only.'].filter(Boolean).join('\n')
}

// A short product name in a goal often ranks its home link above the
// specific version being requested. Score the whole list before pagination.
const version=/\b\d+\.\d+(?:\.\d+)+\b/
const date=/\b(?:19|20)\d\d[-/.年]\d{1,2}[-/.月]\d{1,2}|\b(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)[a-z]*\.?\s+\d{1,2},?\s+\d{4}|\b\d{1,2}\s+[a-z]{3,9}\s+\d{4}\b/gi
export function releaseQuery(goal){
  if(!/版本|发布|\b(?:versions?|releases?)\b/iu.test(goal)||!/日期|时间|\bdates?\b/iu.test(goal))return
  const multiple=/历史|最近[两二2]|\b(?:history|two|both|previous|last 2)\b/iu.test(goal)
  const rank=name=>{
    if(!name)return 0
    if(/(?:prior|past|previous|old(?:er)?|all)\s+(?:releases|versions)|(?:release|version) history|历史版本|发布历史/i.test(name))return multiple?4:1
    if(version.test(name))return /^(?:download|install|下载|安装)/i.test(name)?0:multiple?1:4
    if(/\b(?:pre-releases?|beta|alpha)\b/i.test(name)&&/stable|正式|稳定/i.test(goal))return 0
    return /\b(?:releases?|changelog|versions?|downloads?)\b|发布|版本|下载/i.test(name)?2:0
  }
  return {rank,multiple}
}

export function releaseMenu(query,seen,options){
  const dates=new Set(seen.join(' | ').match(date))
  const enough=dates.size>=(query.multiple?2:1)
  const links=options.filter(x=>x.action.op==='press'&&query.rank(x.action.name)>0)
  const best=Math.max(...links.map(x=>query.rank(x.action.name)))
  const shortlist=links.filter(x=>query.rank(x.action.name)===best)
  const extras=options.filter(x=>x.action.op==='preset'||['U','V'].includes(x.code))
  const more={code:'T',title:'Show all controls',action:{op:'expand'}}
  return {options:[...shortlist,...extras,more],finish:enough,
    hint:enough?'Verify that each version and its date are visible on the requested page. Scroll if needed.':
      'The requested dates are missing. '+(links.length?'Open a relevant link to find them.':'Scroll for more information or choose T for all controls.')}
}

// DataItem has a value even when the cell has no text descendants. Keep
// repeats in separate rows and preserve the left-to-right order of columns.
export function tableRows(items){
  return visibleRows(items).map(row=>row.map(value=>value.replace(/\s+/g,' ')).join(' · '))
}

export function pageText(title,seen,prior,rows,goal){
  const terms=goal.toLowerCase().match(/[\p{L}\p{N}][\p{L}\p{N}_-]{2,}/gu)??[]
  const relevant=rows.filter(row=>terms.some(term=>row.toLowerCase().includes(term)))
  // Prefer matching rows without reordering the complete table for ordinal questions.
  const prioritize=lookup.test(goal)
  // Avoid presenting the same values twice, first as rows and again as a
  // flat stream in which the last cell is adjacent to the next row's date.
  const cells=new Set(rows.flatMap(row=>row.split(' · ')))
  const prose=seen.filter(s=>!cells.has(s))
  const table=[...new Set([...(prioritize?relevant:[]),...rows])].join('\n')
  const text=[...new Set([...prose.filter(s=>!prior.has(s)),...prose.filter(s=>prior.has(s))])]
    .filter(s=>s&&s!==title).join(' | ')
  return [title,table,text].filter(Boolean).join(table?'\n':' | ').slice(0,1500)
}
const lookup=/\b(?:size|price|amount|cost|architecture|file name|row|column)\b|大小|价格|金额|规格|文件名|表格/iu

// Filenames can be visible in summary cards long before their table rows.
// Carry an unambiguous candidate across scrolls instead of joining it to
// whichever number happened to be visible on the first screen.
const filename=/\b[\w-]+(?:[.][\w-]+)*[.][a-z][a-z\d]{1,7}\b/gi
const amount=/\b\d+(?:[.,]\d+)?\s*(?:[KMGT]i?B|bytes?)\b/i
export function fileEvidence(goal,seen,rows,previous){
  if(!/文件|安装包|包名|\b(file|filename|installer|archive|package)\b/iu.test(goal)
    ||!/大小|体积|\bsize\b/iu.test(goal))return
  const terms=goal.toLowerCase().match(/[a-z][\w-]{2,}/g)??[]
  const names=new Set()
  for(const line of seen){
    for(const name of line.match(filename)??[]){
      if(terms.some(t=>name.toLowerCase().split(/[._-]/).includes(t))||goal.includes(name))names.add(name)
    }
  }
  const target=previous?.target??(names.size===1?[...names][0]:undefined)
  if(!target)return
  const row=rows.find(s=>s.split(' · ').some(c=>c===target)&&amount.test(s))
  return {target,row}
}
function requests(goal){
  const parts=goal.split(/(?:[.!?](?=\s|$)|[,;，。！？；\n]|\b(?:and then|then|and)\b|接着|然后|再)/iu)
  return parts.map(s=>s.trim().match(/^(?:please\s+|请)?(?:open\s+|click\s+|select\s+|tap\s+|press\s+|打开|点击|点开|选择|按下)(?:on\s+)?(?:the\s+)?(?:exact\s+)?(.+)$/iu)?.[1]?.trim())
    .filter(s=>s&&s.length<=100)
}
function matches(target,name){
  const label=canonical(name)
  const wanted=canonical(target)
  return label===wanted||label.length>=4&&wanted.startsWith(label)&&label.length>=wanted.length/2
}

export function nextIntent(goal,completed){
  const todo=requests(goal)
  let i=0
  for(const action of completed)if(i<todo.length&&matches(todo[i],action))i++
  return todo[i]
}

export function focusedMenu(goal,completed,options,expanded,rows=[],evidence,filledField){
  const standard={options,hint:'',finish:true}
  const todo=requests(goal)
  const wanted=nextIntent(goal,completed)
  const available=wanted?options.filter(x=>x.action.op==='press'&&matches(wanted,x.action.name))
    .sort((a,b)=>b.action.name.length-a.action.name.length):[]
  const filled=options.some(x=>x.action.submit)
  const stillFilling=!completed.length&&filled&&/\b(search|enter|fill|type)\b|输入|填写|搜索/iu.test(goal)
  if(!expanded&&stillFilling&&!filledField&&/\bsearch\b|搜索/iu.test(goal)){
    const pairs=options.filter(x=>x.action.op==='set'&&x.action.submit)
    if(pairs.length===1){
      const {ref,name,text,submit}=pairs[0].action
      // Prefer a verified equivalent when an installed preset already
      // performs this exact fill and submit followed by a wait.
      const verified=options.some(x=>{
        if(x.action.op!=='preset'||x.action.steps?.length!==3)return false
        const [fill,press,wait]=x.action.steps
        return fill.op==='set'&&fill.name===name&&fill.text===text&&press.op==='press'
          &&press.role===submit.role&&press.name===submit.name&&wait.op==='wait'
      })
      const choices=options.filter(x=>x.action.op==='preset'||x.action.op==='set'&&x.action.ref===ref&&!(verified&&x.action.submit))
      return {options:[...choices,{code:'T',title:'Show all controls',action:{op:'expand'}}],
        finish:false,hint:'Choose how to enter the requested query. Submit only after the field is filled. T shows all controls.'}
    }
  }
  const table=!wanted&&lookup.test(goal)&&rows.some(row=>row.includes(' · '))
  if(!table&&(stillFilling||(!completed.length&&!available.length)))return standard
  if(expanded)return wanted?{options,finish:true,hint:'Still requested: '+wanted+'. Select the matching control or scroll to find it.'}:standard
  const reading=todo.length&&!wanted&&/\b(report|tell|read|what|which|return|give|find)\b|报告|告诉|读出|返回|查询/iu.test(goal)
  if(!reading&&!wanted&&!table)return standard
  // Retain manual exploration (including coordinate mode) via a separate
  // page. Never execute a matched instruction just because it was parsed.
  const auxiliary=options.filter(x=>['U','V'].includes(x.code)||x.action.op==='preset')
  const reveal={code:'T',title:'Show all controls',action:{op:'expand'}}
  const menu=[...available,...auxiliary,reveal]
  if(table&&evidence)return {options:menu,finish:!!evidence.row,
    hint:evidence.row?'The matching row is visible. Choose Z if ready to answer.':
      'The size of '+evidence.target+' is not visible in its row yet. Scroll down (V) to find that row. Other file sizes do not count.'}
  if(table)return {options:menu,finish:true,
    hint:'Read the table. Match all requested fields on the same row. Choose V to see more rows or Z if the full row is visible.'}
  if(reading)return {options:menu,finish:true,
    hint:'All explicitly requested clicks have been sent. Choose Z to report the data if visible. Scroll for missing facts.'}
  if(available.length)return {options:menu,finish:false,
    hint:'Still requested: '+wanted+'. Choose the matching control to open it. T shows alternative actions.'}
  return {options:menu,finish:false,
    hint:'Still requested: '+wanted+'. No matching control is visible. Scroll down (V) to find it, or T for all controls.'}
}

export function answerPrompt(goal,labels,history){
  const compare=/\b(before|afterwards|previous|compare|both|separately|remember|difference|first page)\b|前后|分别|比较|区别|记住|两页|上一页/iu.test(goal)
  // Preserve order for tables. Previous viewports often contain the same
  // headings and different rows, so include them only for cross-page tasks.
  const sources=compare?history.filter(h=>h.evidence).map(h=>'Previous page ['+h.title+'] '+h.evidence):[]
  const clauses=goal.split(/(?:[.!?](?=\s|$)|[。！？\n])/u).filter(x=>x.trim())
  const query=clauses.at(-1)?.trim()
  const question=query&&/\b(report|tell|what|which|list|return|give)\b|报告|告诉|列出|返回|多少|哪些/iu.test(query)?query:goal
  return [...sources,'Current page: '+labels,'Question: '+question,
    'Return just the requested facts in the language of the question. Copy names and numbers exactly, in screen order. If a fact is absent, say unknown.'].join('\n')
}
