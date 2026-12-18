import { appendFileSync, readFileSync, realpathSync, statSync } from 'node:fs'
import { isAbsolute, relative, resolve, sep } from 'node:path'
import { pathToFileURL } from 'node:url'

const marker = '<!-- throng:test-summary:v1 -->'
const count = n => Number.isSafeInteger(n) && n >= 0
const safe = s => String(s ?? '').replace(/\x1b\[[0-9;]*m/g, '').replace(/[\x00-\x1f`<>@\u202a-\u202e\u2066-\u2069]/g,' ').trim().slice(0,150)

function playwright(r) {
  const {expected,unexpected,skipped,flaky,duration} = r.stats
  if (![expected,unexpected,skipped,flaky].every(count)) throw Error('Incomplete Playwright report')
  const failures = []
  function visit(suite) {
    for (const spec of suite.specs ?? []) {
      for (const t of spec.tests ?? []) {
        if (t.status !== 'unexpected') continue
        failures.push({name:spec.file,assertionResults:[{status:'failed',fullName:spec.title,
          failureMessages:[t.results?.at(-1)?.error?.message]}]})
      }
    }
    for (const child of suite.suites ?? []) visit(child)
  }
  r.suites.forEach(visit)
  return {numTotalTests:expected+unexpected+skipped+flaky,numPassedTests:expected,numFailedTests:unexpected,
    numPendingTests:skipped,flaky,startTime:0,testResults:[...failures,{endTime:duration}],success:!r.errors?.length}
}

export function summary(r, workspace) {
  const browser = Array.isArray(r.suites) && r.stats
  if (browser) r = playwright(r)
  const {numTotalTests:n,numPassedTests:p,numFailedTests:f,numPendingTests:s=0,numTodoTests:t=0} = r
  // In bail mode Vitest includes pending assertions in the total but not the skipped count.
  const remaining = n-p-f-s-t-(browser ? r.flaky : 0)
  const pending = remaining > 0 && f > 0 && !browser && Array.isArray(r.testResults)
    ? r.testResults.reduce((sum,suite)=>sum+(suite.assertionResults ?? []).filter(a=>a.status==='pending').length,0) : 0
  if (![n,p,f,s,t].every(count) || remaining !== pending || !Array.isArray(r.testResults))
    throw Error('Expected a complete Jest or Vitest JSON report')
  const ends = r.testResults.map(x=>x.endTime).filter(x=>Number.isFinite(x) && x >= 0)
  const elapsed = count(r.startTime) && ends.length && Math.max(...ends)>=r.startTime
    ? ' · '+((Math.max(...ends)-r.startTime)/1000).toFixed(2)+' s' : ''
  const lines = [browser ? '### Throng · Playwright results' : '### Throng · Test results', '', n+' total · '+p+(browser ? ' expected · ' : ' passed · ')+f+' failed · '+s+' skipped · '+(browser ? r.flaky+' flaky' : t+' todo')+(pending ? ' · '+pending+' pending' : '')+elapsed]
  let shown = 0
  for (const suite of r.testResults) {
    const file = safe(String(suite.name || '').replace(workspace+sep,'').replace(workspace+'/',''))
    for (const a of suite.assertionResults ?? []) {
      if (a.status !== 'failed' || shown >= 8) continue
      const error = String(a.failureMessages?.[0] || '').split(/\r?\n/).find(x=>x.trim())
      lines.push('', '- `'+file+'` · `'+safe(a.fullName || a.title)+'`'+(error ? ' · `'+safe(error)+'`' : ''))
      shown++
    }
  }
  if(f>shown) lines.push('',(f-shown)+' additional failed tests. See the job log for details.')
  if(r.success === false && !f) lines.push('', 'The runner reported a suite error. Check the job log.')
  return lines.join('\n')
}

export async function publish(env, event, text, request=fetch) {
  const pr=event.pull_request, repo=env.GITHUB_REPOSITORY, token=env.INPUT_TOKEN
  if (env.INPUT_COMMENT!=='true' || !token || env.GITHUB_EVENT_NAME!=='pull_request' ||
      !pr?.number || pr.head.repo?.full_name!==repo || pr.user?.login==='dependabot[bot]') return 'summary'
  const root=env.GITHUB_API_URL+'/repos/'+repo
  const call=async(method,path,body)=>{
    const res=await request(root+path,{method,headers:{Authorization:'Bearer '+token,Accept:'application/vnd.github+json','Content-Type':'application/json'},
      redirect:'error',signal:AbortSignal.timeout(6000),body:body?JSON.stringify({body}):undefined})
    if(!res.ok) throw Error('GitHub declined comment access')
    return res.json()
  }
  const path='/issues/'+pr.number+'/comments'
  let prev
  for(let page=1; page<=10; page++){
    const cs=await call('GET',path+'?per_page=100&page='+page)
    prev=cs.find(c=>c.user?.login==='github-actions[bot]' && c.user.type==='Bot' && c.body?.startsWith(marker+'\n'))
    if(prev || cs.length<100) break
    if(page===10) return 'summary'
  }
  const live=await call('GET','/pulls/'+pr.number)
  if(live.state!=='open' || live.head.sha!==pr.head.sha || live.base.sha!==pr.base.sha) return 'stale'
  const body=[marker,text,'','[Run '+env.GITHUB_RUN_ID+']('+env.GITHUB_SERVER_URL+'/'+repo+'/actions/runs/'+env.GITHUB_RUN_ID+') · `'+pr.head.sha.slice(0,8)+'`'].join('\n')
  if(prev?.body===body) return 'unchanged'
  if(prev) await call('PATCH','/issues/comments/'+prev.id,body)
  else await call('POST',path,body)
  return prev?'updated':'created'
}

export async function run(env, request=fetch) {
  const root=realpathSync(env.GITHUB_WORKSPACE)
  let text
  try {
    const file=realpathSync(resolve(root,env.INPUT_REPORT))
    const path=relative(root,file)
    if(isAbsolute(path) || path.startsWith('..'+sep) || !statSync(file).isFile() || statSync(file).size>16*1024*1024) throw Error()
    text=summary(JSON.parse(readFileSync(file,'utf8')),root)
  } catch {
    text='### Throng · Test results unavailable\n\nCheck the reporter path, JSON output and 16 MiB size limit.'
  }
  appendFileSync(env.GITHUB_STEP_SUMMARY,text+'\n\n[Throng plans for private repositories and cloud run history](https://throng.tensorust.com/pricing)\n')
  try { return await publish(env,JSON.parse(readFileSync(env.GITHUB_EVENT_PATH,'utf8')),text,request) }
  catch { console.log('PR comment unavailable. Results are in the job summary.'); return 'summary' }
}
if(process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  run(process.env).catch(()=>{console.log('Unable to write the job summary. Check runner permissions.')})
}
