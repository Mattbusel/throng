import {test} from 'node:test'
import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {diagnostics} from './convert.mjs'

const load = () => JSON.parse(readFileSync(new URL('sample.json', import.meta.url)))
const head = load().head

test('groups reviewers on one line and keeps the strongest severity', () => {
  const r = load()
  assert.equal(diagnostics(r, head).diagnostics[0].severity, 'WARNING')
  r.lines['src/limit.rs:17'].push({...r.reviewers[1], priority:'P1', reason:'fails\n::error::%0A'})
  r.reviewers[1].count++
  r.verdict = 'BLOCK'
  const out = diagnostics(r, head).diagnostics
  assert.equal(out.length, 1)
  assert.equal(out[0].severity, 'ERROR')
  assert.equal(out[0].location.range.start.line, 17)
  assert.doesNotMatch(out[0].message, /::|%|\n/)
})

test('a failing test can block even without a P1, without leaking test output', () => {
  const r = load()
  r.test = {passed:false, error:'private test output'}
  r.verdict = 'BLOCK'
  assert.doesNotMatch(JSON.stringify(diagnostics(r,head)), /private/)
})

test('rejects stale, incomplete, truncated and inconsistent evidence', () => {
  for (const patch of [{head:'1'.repeat(40)},{stable:false},{lines:{}},{verdict:'INCOMPLETE'},
                       {verdict:'BLOCK'},{reviewers:[]},{test:null}]) {
    assert.throws(() => diagnostics({...load(), ...patch},head))
  }
})

test('rejects unsafe annotation paths', () => {
  for (const key of ['/a:1','../a:2','a/../b:3','a:0','a%0A:1','a,foo:2','a\nb:3']) {
    const r = load()
    r.lines = {[key]:Object.values(r.lines)[0]}
    assert.throws(() => diagnostics(r,head))
  }
})

test('accepts an actual review result from two fixture reviewers over a Git diff', async t => {
  const {review} = await import('../../review.mjs')
  const {execFileSync} = await import('node:child_process')
  const {mkdtempSync, writeFileSync, rmSync} = await import('node:fs')
  const {tmpdir} = await import('node:os')
  const {join} = await import('node:path')
  const cwd = mkdtempSync(join(tmpdir(),'throng-rd-'))
  t.after(() => rmSync(cwd,{recursive:true,force:true}))
  const git = (...args) => execFileSync('git', ['-c','user.name=Test','-c','user.email=test@example.invalid','-c','commit.gpgsign=false',...args], {cwd})
  git('init','-q','-b','main')
  for (const op of ['<=','<']) {
    writeFileSync(join(cwd,'limit.js'), 'module.exports = n => n ' + op + ' 10\n')
    git('add','limit.js')
    git('commit','-qm','limit ' + op)
  }
  const report = await review({cwd,base:'HEAD^',agents:['claude','codex'],
    check:[process.execPath,'-e',"process.exit(require('./limit.js')(10) ? 0 : 1)"],
    reader:async agent => agent==='claude' ? [{path:'limit.js',line:1,priority:'P1',reason:'10 was excluded.'}] : []})
  assert.equal(report.test.passed,false)
  const output = diagnostics(report, git('rev-parse','HEAD').toString().trim())
  assert.equal(output.diagnostics[0].location.path,'limit.js')
  assert.equal(output.diagnostics[0].severity,'ERROR')
})
