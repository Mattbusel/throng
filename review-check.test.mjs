import test from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync,spawnSync} from 'node:child_process'
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs'
import {join,resolve} from 'node:path'
import {tmpdir} from 'node:os'
import {review} from './review.mjs'
import {inspectReport} from './plugins/throng-review/skills/verify-pull-request/scripts/inspect.mjs'

test('help links to cloud plans without changing machine output',()=>{
  const help=execFileSync(process.execPath,['integrations/reviewdog/check.mjs','--help'],{encoding:'utf8'})
  assert.ok(help.includes('https://throng.tensorust.com/pricing'))
})

function fixture(t){
  const cwd=mkdtempSync(join(tmpdir(),'throng-review-test-'))
  t.after(()=>rmSync(cwd,{recursive:true,force:true}))
  const git=(...a)=>execFileSync('git',['-c','core.autocrlf=false','-c','user.name=Test','-c','user.email=test@example.invalid','-c','commit.gpgsign=false',...a],{cwd})
  git('init','-q','-b','main')
  for(const op of ['<=','<']){
    writeFileSync(join(cwd,'x.js'),'module.exports = n => n '+op+' 10\n')
    git('add','x.js')
    git('commit','-qm','limit '+op)
  }
  return {cwd,base:'HEAD^',agents:['claude','codex'],check:[process.execPath,'-e','process.exit(0)'],reader:async()=>[]}
}

const run=(cwd,...args)=>spawnSync(process.execPath,[resolve('integrations/reviewdog/check.mjs'),'--base','HEAD^',...args],{cwd,encoding:'utf8'})
const file=cwd=>join(cwd,'.git','throng-review.json')
test('check report produced by review, refuse modified tree and wrong head',async t=>{
  const args=fixture(t)
  const r=await review(args)
  writeFileSync(file(args.cwd),JSON.stringify(r))
  const out=run(args.cwd)
  assert.equal(out.status,0,out.stderr)
  assert.throws(()=>inspectReport({...r,head:'different'},args.base,args.cwd),/Stale/)
  assert.throws(()=>inspectReport({...r,from:'different'},args.base,args.cwd),/Stale/)
  writeFileSync(join(args.cwd,'changed.txt'),'new file')
  assert.equal(run(args.cwd).status,2)
})
test('two reviewers on the same line stay separate and P1 blocks',async t=>{
  const args=fixture(t)
  const r=JSON.parse(JSON.stringify(await review({...args,reader:async agent=>[{path:'x.js',line:1,priority:agent==='claude'?'P1':'P2',reason:'boundary'}]})))
  writeFileSync(file(args.cwd),JSON.stringify(r))
  const out=run(args.cwd,'--rdjsonl')
  assert.equal(out.status,3,out.stderr)
  const rows=out.stdout.trim().split('\n').map(s=>JSON.parse(s))
  assert.deepEqual(rows.map(d=>d.severity),['ERROR','WARNING'])
  assert.deepEqual(rows[0].location,{path:'x.js',range:{start:{line:1}}})
  assert.throws(()=>inspectReport({...r,verdict:'PASS'},args.base,args.cwd),/contradicts/)
  assert.throws(()=>inspectReport({...r,lines:{}},args.base,args.cwd),/count mismatch/)
  assert.throws(()=>inspectReport({...r,lines:{'../x.js:1':r.lines['x.js:1']}},args.base,args.cwd),/Invalid line group/)
})
test('a real failing test without annotations still blocks',async t=>{
  const args=fixture(t)
  args.check=[process.execPath,'-e',"require('node:assert')(require('./x.js')(10))"]
  const r=await review(args)
  writeFileSync(file(args.cwd),JSON.stringify(r))
  const out=run(args.cwd,'--rdjsonl')
  assert.equal(out.status,3,out.stderr)
  assert.equal(out.stdout,'')
})
test('invalid input stays private and incomplete',t=>{
  const {cwd}=fixture(t)
  assert.equal(run(cwd).status,2)
  writeFileSync(file(cwd),'confidential invalid document')
  const out=run(cwd)
  assert.equal(out.status,2)
  assert.doesNotMatch(out.stderr,/confidential/)
})
