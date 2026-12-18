import test from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync} from 'node:child_process'
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs'
import {join} from 'node:path'
import {tmpdir} from 'node:os'
import {changed,validate,review} from './review.mjs'

const finding={path:'x.js',line:1,priority:'P1',reason:'The limit no longer includes 10.'}
test('handles context, deletions and multiple hunks',()=>{
  const diff='diff --git a/x.js b/x.js\n--- a/x.js\n+++ b/x.js\n@@ -1,2 +1,2 @@\n-old\n+new\n unchanged\n@@ -9 +9,2 @@\n other\n+added'
  const loc=changed(diff)
  assert.deepEqual([...loc],['x.js:1','x.js:10'])
  assert.deepEqual(validate(JSON.stringify({findings:[finding]}),loc),[finding])
  for(const raw of ['pass','{}',...['priority','reason','path','line'].map(k=>JSON.stringify({findings:[{...finding,[k]:null}]}))])
    assert.throws(()=>validate(raw,loc))
  assert.throws(()=>validate(JSON.stringify({findings:[{...finding,line:2}]}),loc))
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
test('real failed assertion overrides two empty reviews',async t=>{
  const args=fixture(t)
  args.check=[process.execPath,'-e',"require('node:assert')(require('./x.js')(10))"]
  const r=await review(args)
  assert.equal(r.test.passed,false)
  assert.equal(r.verdict,'BLOCK')
})
test('one P1 blocks even if tests pass and both findings share a line',async t=>{
  const r=await review({...fixture(t),reader:async agent=>[{...finding,priority:agent==='claude'?'P1':'P2'}]})
  assert.equal(r.test.passed,true)
  assert.equal(r.lines['x.js:1'].length,2)
  assert.equal(r.verdict,'BLOCK')
})
test('parallel readers both start before either returns, P2 is advisory',async t=>{
  let count=0,release
  const gate=new Promise(done=>{release=done})
  const timer=setTimeout(release,3000)
  try{
    const r=await review({...fixture(t),reader:async()=>{
      if(++count===2)release()
      await gate
      assert.equal(count,2)
      return [{...finding,priority:'P2'}]
    }})
    assert.equal(r.verdict,'PASS')
  }finally{clearTimeout(timer)}
})
test('missing reviewer is incomplete',async t=>{
  const r=await review({...fixture(t),reader:async()=>{throw Error('offline')}})
  assert.equal(r.verdict,'INCOMPLETE')
})
test('dirty input refused and mutation during tests invalidates the report',async t=>{
  const a=fixture(t)
  a.check=[process.execPath,'-e',"require('fs').writeFileSync('x.js','changed')"]
  assert.equal((await review(a)).verdict,'INCOMPLETE')
  await assert.rejects(review(a),/stash/)
})
test('demo exercises both verdicts',()=>{
  const out=execFileSync(process.execPath,['review.mjs','--demo'],{encoding:'utf8'})
  assert.match(out,/BLOCK[\s\S]+PASS/)
})

test('reference samples exclude the patch and are bounded',async()=>{
  const {referenceContext}=await import('./review.mjs')
  const hits=Array.from({length:55},(_,i)=>({path:i?'call'+i+'.rs':'test.rs',line:3,example:'use example;'}))
  const selected=referenceContext(hits,'diff --git a/test.rs b/test.rs\n')
  assert.equal(selected.length,32)
  assert.equal(selected[0].path,'call1.rs')
  assert.equal(referenceContext([{...hits[0],example:'x'.repeat(12001)}],'').length,0)
})
test('reference arguments are not interpreted as command flags',async t=>{
  await assert.rejects(review({...fixture(t),context:['--apply']}),/Use --context/)
})
test('native impact supplies an unchanged caller to both readers',{skip:!process.env.THRONG_TEST_NATIVE},async t=>{
  const a=fixture(t)
  const git=(...args)=>execFileSync('git',['-c','user.name=Test','-c','user.email=test@example.invalid',...args],{cwd:a.cwd})
  writeFileSync(join(a.cwd,'caller.rs'),'fn main() { calculate(5); }\n')
  writeFileSync(join(a.cwd,'lib.rs'),'fn calculate(x: i32) -> i32 { x }\n')
  git('add','.');git('commit','-qm','original')
  writeFileSync(join(a.cwd,'lib.rs'),'fn calculate(x: i32, y: i32) -> i32 { x+y }\n')
  git('commit','-qam','change signature')
  let seen=0
  const result=await review({...a,context:['calculate'],reader:async(_agent,_role,_diff,_lines,related)=>{
    assert.deepEqual(related,[{path:'caller.rs',line:1,example:'fn main() { calculate(5); }'}])
    seen++
    return []
  }})
  assert.equal(seen,2)
  assert.equal(result.referenceFiles,1)
})
