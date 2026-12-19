// The throng Stop hook (editors/claude-code/hooks/throng-stop.mjs) against a
// fake throng CLI, plus one case against the real CLI when THRONG_EXE is set.
import test from 'node:test'
import assert from 'node:assert/strict'
import {execFileSync, spawnSync} from 'node:child_process'
import {existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs'
import {join, resolve} from 'node:path'
import {tmpdir} from 'node:os'

const HOOK = resolve('editors/claude-code/hooks/throng-stop.mjs')

const FAKE = `
import {appendFileSync} from 'node:fs'
const args = process.argv.slice(2)
appendFileSync(process.env.FAKE_THRONG_LOG, process.pid + ' ' + args.join(' ') + '\\n')
const mode = process.env.FAKE_THRONG_MODE
const unit = (o) => ({unit: 'test', ok: true, exit_code: 0, passed: 3, failed: 0, cached: false, failing: [], flaky: [], output_tail: '', ...o})
const out = (v, code) => { process.stdout.write(JSON.stringify(v) + '\\n'); process.exit(code) }
const pytestTail = '=== short test summary info ===\\nFAILED tests/test_calc.py::test_add - assert -1 == 5\\nFAILED tests/test_calc.py::test_neg - assert 1 == -1\\n2 failed, 1 passed in 0.21s'
if (mode === 'pass') out({profile: 'test', ok: true, outcome: 'ran', summary: 'ok test', units: [unit({})], gates: []}, 0)
if (mode === 'fail') out({profile: 'test', ok: false, outcome: 'ran', summary: 'FAIL test, 1 passed, 2 failed', units: [unit({ok: false, exit_code: 1, passed: 1, failed: 2, output_tail: pytestTail})], gates: []}, 2)
if (mode === 'fail-exit3') out({profile: 'test', ok: false, outcome: 'ran', summary: 'FAIL test', units: [unit({ok: false, exit_code: 1, failing: ['calc::adds_negatives']})], gates: []}, 3)
if (mode === 'fail-rust') out({profile: 'test', ok: false, outcome: 'ran', summary: 'FAIL test', units: [unit({ok: false, exit_code: 101, failing: ['calc::adds_negatives'], output_tail: 'test calc::adds_negatives ... FAILED'})], gates: []}, 2)
if (mode === 'disagree') out({profile: 'test', ok: true, outcome: 'ran', summary: 'ok', units: [unit({})], gates: []}, 2)
if (mode === 'garbage') { process.stdout.write('this is not json\\n'); process.exit(2) }
if (mode === 'nochecks') { process.stderr.write("throng: unknown check profile 'test'\\n"); process.exit(1) }
if (mode === 'old') {
  if (args.includes('--json')) { process.stderr.write("error: unexpected argument '--json' found\\n"); process.exit(2) }
  process.stdout.write('test                             FAIL  exit   1      1 passed   1 failed\\nFAIL test, 1 passed, 1 failed\\n'); process.exit(2)
}
if (mode === 'hang') setTimeout(() => {}, 120000)
`

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'throng-stop-hook-'))
  t.after(() => rmSync(dir, {recursive: true, force: true}))
  const repo = join(dir, 'repo')
  mkdirSync(repo)
  const git = (...a) => execFileSync('git', ['-c', 'core.autocrlf=false', '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', ...a], {cwd: repo})
  git('init', '-q', '-b', 'main')
  writeFileSync(join(repo, 'calc.py'), 'def add(a, b):\n    return a - b\n')
  git('add', '.')
  git('commit', '-qm', 'base')
  const fake = join(dir, 'fake-throng.mjs')
  writeFileSync(fake, FAKE)
  const log = join(dir, 'throng.log')
  writeFileSync(log, '')
  const session = 'session-' + Math.random().toString(36).slice(2)
  let n = 0
  const f = {
    repo,
    log,
    edit: () => writeFileSync(join(repo, 'calc.py'), `def add(a, b):\n    return a + b  # edit ${++n}\n`),
    calls: () => readFileSync(log, 'utf8').split('\n').filter(Boolean),
    hook(mode, extra = {}, envExtra = {}) {
      const input = {session_id: session, transcript_path: join(dir, 't.jsonl'), cwd: repo, hook_event_name: mode === 'stop' ? 'Stop' : 'UserPromptSubmit', stop_hook_active: false, ...extra}
      const e = {...process.env, THRONG_BIN: fake, FAKE_THRONG_LOG: log, FAKE_THRONG_MODE: 'pass', THRONG_HOOK_STATE: join(dir, 'state'), ...envExtra}
      for (const k of ['THRONG_HOOK_DISABLE', 'THRONG_HOOK_MAX_BLOCKS', 'THRONG_HOOK_PROFILE', 'CLAUDE_PLUGIN_DATA', 'PLUGIN_DATA']) if (!(k in envExtra)) delete e[k]
      const r = spawnSync(process.execPath, [HOOK, mode], {input: typeof extra === 'string' ? extra : JSON.stringify(input), encoding: 'utf8', env: e, timeout: 60000})
      assert.equal(r.status, 0, r.stderr)
      const out = r.stdout.trim()
      assert.ok(!out.includes('\n'), `one JSON line at most on stdout, got: ${out}`)
      return out ? JSON.parse(out) : null
    }
  }
  return f
}

test('failing checks block and name the failing tests', t => {
  const f = fixture(t)
  assert.equal(f.hook('turn-start'), null)
  f.edit()
  const r = f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail'})
  assert.equal(r.decision, 'block')
  assert.match(r.reason, /tests\/test_calc\.py::test_add/)
  assert.match(r.reason, /tests\/test_calc\.py::test_neg/)
  assert.match(r.reason, /block 1 of 3/)
  const calls = f.calls()
  assert.equal(calls.length, 1)
  assert.match(calls[0], /^\d+ check --repo \S.* --json$/)
})

test('passing checks allow the stop with one line', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  const r = f.hook('stop', {}, {FAKE_THRONG_MODE: 'pass'})
  assert.equal(r.decision, undefined)
  assert.match(r.systemMessage, /^throng: checks passed for this change \(3 tests passed, profile test\)\.$/)
})

test('engine-recorded failing names are used when present', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  const r = f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail-rust'})
  assert.equal(r.decision, 'block')
  assert.match(r.reason, /Failing: calc::adds_negatives\./)
  // A failing result blocks whatever non-zero exit code a later CLI uses for it.
  f.edit()
  assert.equal(f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail-exit3'}).decision, 'block')
})

test('no changed files allow without running throng', t => {
  const f = fixture(t)
  f.edit() // uncommitted work from before the turn does not count as this turn's change
  f.hook('turn-start')
  assert.equal(f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail'}), null)
  assert.deepEqual(f.calls(), [])
  // Without a recorded turn start, a clean tree also skips throng.
  const g = fixture(t)
  assert.equal(g.hook('stop', {}, {FAKE_THRONG_MODE: 'fail'}), null)
  assert.deepEqual(g.calls(), [])
})

test('loop guard: blocks 3 times per session, then allows with a clear message', t => {
  const f = fixture(t)
  f.hook('turn-start')
  for (let i = 1; i <= 3; i++) {
    f.edit()
    const r = f.hook('stop', {stop_hook_active: i > 1}, {FAKE_THRONG_MODE: 'fail'})
    assert.equal(r.decision, 'block', `attempt ${i}`)
    assert.match(r.reason, new RegExp(`block ${i} of 3`))
  }
  f.edit()
  const r = f.hook('stop', {stop_hook_active: true}, {FAKE_THRONG_MODE: 'fail'})
  assert.equal(r.decision, undefined)
  assert.match(r.systemMessage, /checks still fail \(tests\/test_calc\.py::test_add, tests\/test_calc\.py::test_neg\) after 3 blocked stops in this session\. The stop is allowed/)
  // A pass resets the budget.
  f.edit()
  assert.match(f.hook('stop', {stop_hook_active: true}, {FAKE_THRONG_MODE: 'pass'}).systemMessage, /passed/)
  f.edit()
  assert.equal(f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail'}).decision, 'block')
})

test('stop_hook_active with no edits since the block allows without rerunning', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  assert.equal(f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail'}).decision, 'block')
  const before = f.calls().length
  const r = f.hook('stop', {stop_hook_active: true}, {FAKE_THRONG_MODE: 'fail'})
  assert.equal(r.decision, undefined)
  assert.match(r.systemMessage, /no edits since the last block/)
  assert.equal(f.calls().length, before)
})

test('malformed throng output fails open with a warning', t => {
  const f = fixture(t)
  f.hook('turn-start')
  for (const [mode, pattern] of [
    ['garbage', /warning, could not read the check result \(exit 2, output was not check JSON\)/],
    ['disagree', /warning, could not read the check result \(exit 2 disagrees with ok=true\)/]
  ]) {
    f.edit()
    const r = f.hook('stop', {}, {FAKE_THRONG_MODE: mode})
    assert.equal(r.decision, undefined, mode)
    assert.match(r.systemMessage, pattern)
  }
  const bad = f.hook('stop', 'not json at all')
  assert.equal(bad.decision, undefined)
  assert.match(bad.systemMessage, /input was not JSON/)
})

test('missing CLI, no checks, and timeouts allow with a warning', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  assert.match(f.hook('stop', {}, {THRONG_BIN: join(f.repo, 'no-such-throng')}).systemMessage, /throng CLI was not found/)
  assert.match(f.hook('stop', {}, {FAKE_THRONG_MODE: 'nochecks'}).systemMessage, /no checks found for this repository/)
  const t0 = Date.now()
  const r = f.hook('stop', {}, {FAKE_THRONG_MODE: 'hang', THRONG_HOOK_TIMEOUT: '1'})
  assert.match(r.systemMessage, /timed out after 1 s/)
  assert.ok(Date.now() - t0 < 30000)
  const pid = Number(f.calls().pop().split(' ')[0])
  let alive = true
  for (let i = 0; i < 50 && alive; i++) {
    try {
      process.kill(pid, 0)
      spawnSync(process.execPath, ['-e', 'setTimeout(()=>{},100)'])
    } catch {
      alive = false
    }
  }
  assert.equal(alive, false, 'the timed-out throng process was killed')
})

test('throng 0.5.x without check --json: falls back to exit code and text', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  const r = f.hook('stop', {}, {FAKE_THRONG_MODE: 'old'})
  assert.equal(r.decision, 'block')
  assert.match(r.reason, /Failing: test\./)
  const calls = f.calls()
  assert.equal(calls.length, 2)
  assert.match(calls[0], / --json$/)
  assert.doesNotMatch(calls[1], /--json/)
})

test('THRONG_HOOK_DISABLE=1 turns the guard off', t => {
  const f = fixture(t)
  f.hook('turn-start')
  f.edit()
  assert.equal(f.hook('stop', {}, {FAKE_THRONG_MODE: 'fail', THRONG_HOOK_DISABLE: '1'}), null)
  assert.deepEqual(f.calls(), [])
})

test('install-codex adds both hooks once and keeps other hooks', t => {
  const home = mkdtempSync(join(tmpdir(), 'throng-codex-home-'))
  t.after(() => rmSync(home, {recursive: true, force: true}))
  const other = {type: 'command', command: 'python3 other.py', timeout: 5}
  writeFileSync(join(home, 'hooks.json'), JSON.stringify({hooks: {Stop: [{hooks: [other]}]}}))
  const run = cmd => execFileSync(process.execPath, [HOOK, cmd], {env: {...process.env, CODEX_HOME: home}, encoding: 'utf8'})
  assert.match(run('install-codex'), /run \/hooks/)
  run('install-codex')
  const cfg = JSON.parse(readFileSync(join(home, 'hooks.json'), 'utf8'))
  const script = join(home, 'hooks', 'throng-stop.mjs').replace(/\\/g, '/')
  assert.ok(existsSync(script))
  assert.deepEqual(cfg.hooks.Stop, [{hooks: [other]}, {hooks: [{type: 'command', command: `node "${script}" stop`, timeout: 600, statusMessage: 'throng: verifying the change'}]}])
  assert.deepEqual(cfg.hooks.UserPromptSubmit, [{hooks: [{type: 'command', command: `node "${script}" turn-start`, timeout: 30}]}])
  run('uninstall-codex')
  assert.deepEqual(JSON.parse(readFileSync(join(home, 'hooks.json'), 'utf8')), {hooks: {Stop: [{hooks: [other]}]}})
})

test('the Claude Code plugin declares both hooks with the shipped script', () => {
  const cfg = JSON.parse(readFileSync('editors/claude-code/hooks/hooks.json', 'utf8'))
  const stop = cfg.hooks.Stop[0].hooks[0]
  const start = cfg.hooks.UserPromptSubmit[0].hooks[0]
  for (const [h, mode] of [
    [stop, 'stop'],
    [start, 'turn-start']
  ]) {
    assert.equal(h.command, 'node')
    assert.deepEqual(h.args, ['${CLAUDE_PLUGIN_ROOT}/hooks/throng-stop.mjs', mode])
  }
  assert.ok(stop.timeout > 540, 'the hook times out the check itself before Claude Code kills it')
})

test('real throng check --json: blocks a failing change, then allows the fix', {skip: !process.env.THRONG_EXE && 'set THRONG_EXE to the built throng binary'}, t => {
  const f = fixture(t)
  let exe = resolve(process.env.THRONG_EXE)
  if (process.platform === 'win32' && !existsSync(exe) && existsSync(exe + '.exe')) exe += '.exe'
  const home = join(f.repo, '..', 'throng-home')
  mkdirSync(home)
  writeFileSync(join(home, 'config.toml'), '')
  writeFileSync(join(f.repo, 'throng.toml'), '[check.test]\nrun = "node check.mjs"\ninputs = ["calc.mjs", "check.mjs"]\n')
  writeFileSync(join(f.repo, 'calc.mjs'), 'export const add = (a, b) => a + b\n')
  writeFileSync(join(f.repo, 'check.mjs'), "import {add} from './calc.mjs'\nconst ok = add(2, -3) === -1\nconsole.log(`test calc::adds_negatives ... ${ok ? 'ok' : 'FAILED'}`)\nprocess.exit(ok ? 0 : 1)\n")
  execFileSync('git', ['add', '.'], {cwd: f.repo})
  execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'checks'], {cwd: f.repo})
  const envs = {THRONG_BIN: exe, THRONG_HOME: home, THRONG_CONFIG: join(home, 'config.toml')}
  f.hook('turn-start', {}, envs)
  writeFileSync(join(f.repo, 'calc.mjs'), 'export const add = (a, b) => Math.abs(a) + Math.abs(b)\n')
  const blocked = f.hook('stop', {}, envs)
  assert.equal(blocked.decision, 'block', JSON.stringify(blocked))
  assert.match(blocked.reason, /Failing: calc::adds_negatives\./)
  writeFileSync(join(f.repo, 'calc.mjs'), 'export const add = (a, b) => a + b + 0\n')
  const allowed = f.hook('stop', {stop_hook_active: true}, envs)
  assert.equal(allowed.decision, undefined, JSON.stringify(allowed))
  assert.match(allowed.systemMessage, /^throng: checks passed for this change/)
})
