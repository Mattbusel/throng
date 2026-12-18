import {test} from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync} from 'node:child_process'
import {mkdtempSync,rmSync,writeFileSync,readFileSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {review} from './review.mjs'
import {inspectReport} from './plugins/throng-review/skills/verify-pull-request/scripts/inspect.mjs'

test('the installable plugin runs the identical review engine',()=>{
  const source=p=>readFileSync(p,'utf8').replace(/\r\n/g,'\n')
  assert.equal(source('review.mjs'),source('plugins/throng-review/skills/verify-pull-request/scripts/review.mjs'))
})
test('offline report validation compares Git, reviewers, line groups, checks and verdict',async t=>{
  const cwd=mkdtempSync(join(tmpdir(),'throng-proof-'))
  t.after(()=>rmSync(cwd,{recursive:true,force:true}))
  const git=(...a)=>execFileSync('git',['-c','core.autocrlf=false','-c','user.name=Test','-c','user.email=test@example.invalid','-c','commit.gpgsign=false',...a],{cwd})
  git('init','-q','-b','main')
  for(const n of [10,9]){
    writeFileSync(join(cwd,'limit.js'),'module.exports = '+n+'\n')
    git('add','.');git('commit','-qm','limit '+n)
  }
  const args={cwd,base:'HEAD^',agents:['claude','claude'],check:[process.execPath,'-e','process.exit(0)']}
  const run=async(priority='P2',opts={})=>JSON.parse(JSON.stringify(await review({...args,...opts,reader:async()=>[{priority,path:'limit.js',line:1,reason:'Check boundary.'}]})))
  const inspect=r=>inspectReport(r,'HEAD^',cwd)
  const ok=await run()
  assert.equal(inspect(ok).advisories,2)
  assert.equal(inspect(ok).verdict,'PASS')
  const blocked=await run('P1')
  assert.equal(inspect(blocked).verdict,'BLOCK')
  assert.throws(()=>inspect({...blocked,verdict:'PASS'}))
  assert.equal(inspect(await run('P2',{check:[process.execPath,'-e','process.exit(1)']})).verdict,'BLOCK')
  for(const change of [{head:'wrong'},{from:'wrong'},{lines:{}},{reviewers:[ok.reviewers[0]]},{lines:{'limit.js:2':ok.lines['limit.js:1']}},{stable:false},{test:{passed:false}}])assert.throws(()=>inspect({...ok,...change}))
  writeFileSync(join(cwd,'new.txt'),'change')
  assert.throws(()=>inspect(ok))
  git('add','.');git('commit','-qm','advance')
  assert.throws(()=>inspect(ok))
})
