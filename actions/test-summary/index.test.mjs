import { test } from 'node:test'
import assert from 'node:assert/strict'
import {mkdtempSync,writeFileSync,readFileSync,rmSync} from 'node:fs'
import {tmpdir} from 'node:os'
import {summary,publish,run} from './index.mjs'

const report={numTotalTests:4,numPassedTests:1,numFailedTests:1,numPendingTests:1,numTodoTests:1,startTime:1000,success:false,
  testResults:[{name:'/work/app.test.ts',endTime:2240,assertionResults:[{status:'failed',fullName:'edge @user `',failureMessages:['expected 2\nstack...']}]}]}
const env={GITHUB_EVENT_NAME:'pull_request',GITHUB_REPOSITORY:'a/b',GITHUB_API_URL:'https://api.github.com',GITHUB_SERVER_URL:'https://github.com',GITHUB_RUN_ID:'15',INPUT_COMMENT:'true',INPUT_TOKEN:'test'}
const pr={number:2,state:'open',head:{repo:{full_name:'a/b'},sha:'a'.repeat(40)},base:{sha:'b'.repeat(40)}}
const event={pull_request:pr}
const text=summary(report,'/work')
function github(comments=[],live=pr){
  const calls=[]
  const request=async(url,{method,body})=>{
    calls.push({method,url,body})
    return Response.json(url.includes('comments?')?comments:live)
  }
  return {calls,request}
}
test('shows counts, elapsed time and one-line failure',()=>{
  assert.match(text,/4 total · 1 passed · 1 failed · 1 skipped · 1 todo · 1.24 s/)
  assert.match(text,/app.test.ts.*edge.*expected 2/)
  assert.doesNotMatch(text,/@user|stack|\/work/)
})
test('does not show missing data as passing',()=>assert.throws(()=>summary({...report,numTotalTests:10},'/work')))
test('posts then edits the same bot comment and skips replays',async()=>{
  const g=github()
  assert.equal(await publish(env,event,text,g.request),'created')
  const body=JSON.parse(g.calls.at(-1).body).body
  assert.ok(!body.includes('throng.tensorust.com/pricing'))
  const c={id:88,user:{type:'Bot',login:'github-actions[bot]'},body}
  const h=github([{...c,id:12,user:{type:'User'}},c])
  assert.equal(await publish(env,event,text,h.request),'unchanged')
  assert.equal(await publish(env,event,text+'!',h.request),'updated')
  assert.equal(h.calls.at(-1).method,'PATCH')
  assert.match(h.calls.at(-1).url,/comments\/88$/)
})
for(const part of ['head','base']) test('ignores older '+part,async()=>{
  const g=github([],{...pr,[part]:{sha:'c'.repeat(40)}})
  assert.equal(await publish(env,event,text,g.request),'stale')
  assert.ok(g.calls.every(c=>c.method==='GET'))
})
for(const [name,options,p] of [['fork',{}, {head:{repo:{full_name:'c/b'}}}],['dependabot',{}, {user:{login:'dependabot[bot]'}}],['push',{GITHUB_EVENT_NAME:'push'},{}],['disabled',{INPUT_COMMENT:'false'},{}]]) test(name+' stays read-only',async()=>{
  const g=github()
  assert.equal(await publish({...env,...options},{pull_request:{...pr,...p}},text,g.request),'summary')
  assert.equal(g.calls.length,0)
})
test('read-only token preserves a real file summary',async t=>{
  const d=mkdtempSync(tmpdir()+'/throng-')
  t.after(()=>rmSync(d,{recursive:true,force:true}))
  writeFileSync(d+'/report.json',JSON.stringify(report))
  writeFileSync(d+'/event.json',JSON.stringify(event))
  const options={...env,GITHUB_WORKSPACE:d,GITHUB_EVENT_PATH:d+'/event.json',INPUT_REPORT:'report.json',GITHUB_STEP_SUMMARY:d+'/results'}
  assert.equal(await run(options,async()=>new Response(null,{status:403})),'summary')
  assert.match(readFileSync(d+'/results','utf8'),/1 failed/)
  assert.ok(readFileSync(d+'/results','utf8').includes('https://throng.tensorust.com/pricing'))
})
test('Vitest fractional end times',()=>{
  assert.match(summary({...report,testResults:[{endTime:1475.42}]},'/work'),/0.48 s/)
})
test('Playwright nested suites keep flaky tests distinct',()=>{
  const r={stats:{expected:1,skipped:2,unexpected:1,flaky:1,duration:2040.8},suites:[{suites:[{specs:[
    {title:'loads',file:'home.spec.ts',tests:[{status:'unexpected',results:[{error:{message:'title missing'}}]}]}
  ]}]}]}
  const md=summary(r,'/work')
  assert.match(md,/5 total · 1 expected · 1 failed · 2 skipped · 1 flaky · 2.04 s/)
  assert.match(md,/home.spec.ts.*loads.*title missing/)
})
test('Vitest bail keeps unfinished tests separate from skipped tests',()=>{
  const early={...report,numPassedTests:0,testResults:[{assertionResults:[{status:'pending'},{status:'failed',fullName:'stops here'}]}]}
  assert.match(summary(early,'/work'),/1 skipped · 1 todo · 1 pending/)
})
