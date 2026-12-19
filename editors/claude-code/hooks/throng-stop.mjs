#!/usr/bin/env node
// throng done-guard: a Stop hook for Claude Code and Codex.
//
// When a turn changed files in a Git repository, the agent may not stop until
// `throng check` passes. Failing checks return the hook's block decision with
// the failing test names, so the agent keeps working. Passing checks, or a
// repository with no checks, allow the stop with one line. Anything this hook
// cannot read (no throng CLI, malformed output, a timeout, a crash) allows the
// stop with a warning: it never blocks forever.
//
//   node throng-stop.mjs turn-start      UserPromptSubmit: remember the tree
//   node throng-stop.mjs stop            Stop: verify the change
//   node throng-stop.mjs install-codex   add both hooks to $CODEX_HOME/hooks.json
//   node throng-stop.mjs uninstall-codex
//
// Stdout carries only the hook JSON. No dependencies; Node 18 or later.
// Environment: THRONG_BIN (throng executable, or a .js/.mjs script),
// THRONG_HOOK_DISABLE=1, THRONG_HOOK_MAX_BLOCKS (default 3),
// THRONG_HOOK_TIMEOUT (seconds, default 540), THRONG_HOOK_PROFILE,
// THRONG_HOOK_STATE (state folder).

import {spawn, spawnSync} from 'node:child_process'
import {createHash} from 'node:crypto'
import {copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync} from 'node:fs'
import {homedir, tmpdir, userInfo} from 'node:os'
import {join, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'

const env = process.env
const SELF = fileURLToPath(import.meta.url)
const MARK = 'throng-stop.mjs'

const intEnv = (k, d) => {
  const n = Number.parseInt(env[k] ?? '', 10)
  return Number.isFinite(n) && n > 0 ? n : d
}
const MAX_BLOCKS = intEnv('THRONG_HOOK_MAX_BLOCKS', 3)
const TIMEOUT_S = intEnv('THRONG_HOOK_TIMEOUT', 540)

const say = obj => {
  if (obj) process.stdout.write(JSON.stringify(obj) + '\n')
}
const note = msg => ({systemMessage: msg})
const firstLine = s =>
  String(s ?? '')
    .split(/\r?\n/)
    .map(l => l.trim())
    .find(Boolean) ?? ''
const clip = (s, n) => (s.length > n ? s.slice(0, n - 3) + '...' : s)

// ---------- git ----------

function git(cwd, args) {
  const r = spawnSync('git', ['-c', 'core.quotepath=off', ...args], {cwd, timeout: 20000, windowsHide: true, maxBuffer: 64 << 20})
  return r.error || r.status !== 0 ? null : r.stdout
}

function repoRoot(cwd) {
  const out = git(cwd, ['rev-parse', '--show-toplevel'])
  const root = out && out.toString('utf8').trim()
  return root || null
}

// HEAD plus the content of every changed, staged or untracked (not ignored)
// file. Equal fingerprints mean the turn changed nothing a check would see.
function fingerprint(root) {
  const st = git(root, ['status', '--porcelain=v1', '-z', '--untracked-files=all'])
  if (st === null) return null
  const head = git(root, ['rev-parse', '-q', '--verify', 'HEAD'])?.toString('utf8').trim() || null
  const h = createHash('sha256')
  h.update(head ?? 'no-head')
  h.update('\0')
  h.update(st)
  const entries = st.toString('utf8').split('\0')
  let seen = 0
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i]
    if (e.length < 4) continue
    if (e[0] === 'R' || e[0] === 'C') i++ // the next entry is the rename source
    if (++seen > 5000) break
    const p = join(root, e.slice(3))
    h.update('\0' + e.slice(3) + '\0')
    try {
      const s = statSync(p)
      if (!s.isFile()) h.update('dir')
      else if (s.size > 16 << 20) h.update(`${s.size}:${s.mtimeMs}`)
      else h.update(readFileSync(p))
    } catch {
      h.update('missing')
    }
  }
  return {fp: h.digest('hex'), dirty: st.length > 0, head}
}

// ---------- per-session state ----------

function stateDir() {
  const base = env.THRONG_HOOK_STATE || env.CLAUDE_PLUGIN_DATA || env.PLUGIN_DATA
  if (base) return join(base, 'stop-hook')
  // The temp folder can be shared by every user of the machine.
  let uid = -1
  try {
    uid = userInfo().uid
  } catch {
    // no user record
  }
  return join(tmpdir(), uid >= 0 ? `throng-stop-hook-${uid}` : 'throng-stop-hook')
}

function statePath(session) {
  const id = createHash('sha256')
    .update(String(session || 'no-session'))
    .digest('hex')
    .slice(0, 32)
  return join(stateDir(), `session-${id}.json`)
}

function loadState(session) {
  try {
    const s = JSON.parse(readFileSync(statePath(session), 'utf8'))
    return s && typeof s === 'object' ? s : {}
  } catch {
    return {}
  }
}

// False when the state could not be written. The loop guard's count lives
// here, so a stop must not be blocked unless this succeeds.
function saveState(session, s) {
  try {
    mkdirSync(stateDir(), {recursive: true, mode: 0o700})
    const p = statePath(session)
    const tmp = `${p}.${process.pid}.tmp`
    writeFileSync(tmp, JSON.stringify(s), {mode: 0o600})
    renameSync(tmp, p)
    return true
  } catch {
    return false
  }
}

function pruneState() {
  try {
    const dir = stateDir()
    const old = Date.now() - 7 * 864e5
    for (const f of readdirSync(dir)) {
      const p = join(dir, f)
      if (f.startsWith('session-') && statSync(p).mtimeMs < old) rmSync(p, {force: true})
    }
  } catch {
    // nothing to prune
  }
}

// ---------- throng ----------

function runThrong(root, json) {
  const bin = env.THRONG_BIN || 'throng'
  const args = ['check', '--repo', root]
  if (env.THRONG_HOOK_PROFILE) args.push('--profile', env.THRONG_HOOK_PROFILE)
  if (json) args.push('--json')
  const [cmd, argv] = /\.[cm]?js$/i.test(bin) ? [process.execPath, [bin, ...args]] : [bin, args]
  return new Promise(done => {
    let out = ''
    let err = ''
    let timedOut = false
    let settled = false
    const finish = r => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      done({stdout: out, stderr: err, timedOut, ...r})
    }
    let child
    try {
      child = spawn(cmd, argv, {cwd: root, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'], detached: process.platform !== 'win32'})
    } catch (e) {
      return done({error: e, stdout: '', stderr: '', timedOut: false})
    }
    const timer = setTimeout(() => {
      timedOut = true
      killTree(child)
    }, TIMEOUT_S * 1000)
    // Decode as a stream so a character split across two chunks stays whole.
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', d => {
      if (out.length < 8 << 20) out += d
    })
    child.stderr.on('data', d => {
      if (err.length < 1 << 20) err += d
    })
    child.on('error', e => finish({error: e}))
    child.on('close', code => finish({code}))
  })
}

// Every process below `pid`, found through parent links. throng's engine
// starts each job in a session of its own, which a process-group kill misses.
function descendants(pid) {
  const r = spawnSync('ps', ['-A', '-o', 'pid=,ppid='], {encoding: 'utf8', timeout: 10000})
  if (r.error || r.status !== 0) return []
  const kids = new Map()
  for (const line of r.stdout.split('\n')) {
    const [p, pp] = line.trim().split(/\s+/).map(Number)
    if (p > 0 && pp > 0) kids.set(pp, [...(kids.get(pp) ?? []), p])
  }
  const found = []
  const todo = [pid]
  while (todo.length) {
    for (const c of kids.get(todo.pop()) ?? []) {
      if (!found.includes(c)) {
        found.push(c)
        todo.push(c)
      }
    }
  }
  return found
}

function killTree(child) {
  if (process.platform === 'win32') {
    spawnSync('taskkill', ['/pid', String(child.pid), '/T', '/F'], {windowsHide: true, stdio: 'ignore'})
  } else {
    // List the tree before killing: orphans lose their parent link.
    const below = descendants(child.pid)
    for (const p of [child.pid, ...below]) {
      for (const target of [-p, p]) {
        try {
          process.kill(target, 'SIGKILL')
        } catch {
          // gone already, or not a group leader
        }
      }
    }
  }
  try {
    child.kill('SIGKILL')
  } catch {
    // already gone
  }
}

function parseJson(text) {
  const t = text.trim()
  for (const cand of [t, t.split(/\r?\n/).filter(Boolean).pop() ?? '']) {
    try {
      const v = JSON.parse(cand)
      if (v && typeof v === 'object' && typeof v.ok === 'boolean' && Array.isArray(v.units)) return v
    } catch {
      // try the next candidate
    }
  }
  return null
}

// Test names from runners whose names the engine does not record itself.
function namesFromOutput(text) {
  const names = []
  const add = n => {
    n = n.trim()
    if (n && !names.includes(n) && names.length < 50) names.push(n)
  }
  for (const line of String(text ?? '').split(/\r?\n/)) {
    let m
    if ((m = /^(?:FAILED|ERROR)\s+(\S+)/.exec(line))) add(m[1]) // pytest
    else if ((m = /^\s*--- FAIL: (\S+)/.exec(line))) add(m[1]) // go test
    else if ((m = /^test (\S+) \.\.\. FAILED$/.exec(line.trim()))) add(m[1]) // cargo test
    else if ((m = /^not ok \d+ - (.+)$/.exec(line.trim()))) add(m[1]) // TAP, node --test
    else if ((m = /^\s*●\s+(.+)$/.exec(line))) add(m[1]) // jest
    else if ((m = /^\s*(?:✕|×)\s+(.+?)(?:\s+\(\d+(?:\.\d+)?\s*m?s\))?$/.exec(line))) add(m[1]) // jest, vitest
  }
  return names
}

// pytest exits 5 when it collects nothing; jest, vitest and mocha print these.
const NO_TESTS = /\bno tests ran\b|\bNo tests found\b|\bNo test files found\b/i
const ranNoTests = u => !(Number(u.passed) > 0) && !(Number(u.failed) > 0) && NO_TESTS.test(String(u.output_tail ?? ''))

const TEST_PATH = /(^|\/)(tests?|specs?|__tests__)\/|(^|\/)(test_[^/]*|[^/]*_test|conftest)\.py$|_test\.go$|\.(test|spec)\.[cm]?[jt]sx?$/i

// Test files deleted since `since` (the turn's starting commit), staged or not.
function deletedTests(root, since) {
  const out = git(root, ['diff', '--name-only', '-z', '--diff-filter=D', since || 'HEAD', '--'])
  return out ? out.toString('utf8').split('\0').filter(p => p && TEST_PATH.test(p)) : []
}

async function verify(root, since) {
  let r = await runThrong(root, true)
  if (!r.error && !r.timedOut && /unexpected argument '--json'/.test(r.stderr)) {
    // throng 0.5.x has no `check --json`: read its exit code and text.
    r = await runThrong(root, false)
    if (!r.error && !r.timedOut && (r.code === 0 || r.code === 2)) {
      const lines = r.stdout.split(/\r?\n/).filter(l => l.trim())
      const summary = lines.pop() ?? ''
      const bad = lines.filter(l => /\sFAIL\s/.test(l)).map(l => l.trim().split(/\s+/)[0])
      return r.code === 0 ? {kind: 'pass', passed: null, profile: null, summary} : {kind: 'fail', names: bad, summary, tail: lines.join('\n')}
    }
  }
  if (r.error && r.error.code === 'ENOENT') return {kind: 'missing'}
  if (r.error) return {kind: 'unreadable', detail: r.error.message}
  if (r.timedOut) return {kind: 'timeout'}
  if (/unknown check profile/i.test(r.stderr)) return {kind: 'nochecks', detail: firstLine(r.stderr)}
  const v = parseJson(r.stdout)
  if (!v) return {kind: 'unreadable', detail: `exit ${r.code}${r.stderr.trim() ? ': ' + clip(firstLine(r.stderr), 160) : ', output was not check JSON'}`}
  if (v.ok && r.code === 0) {
    const passed = v.units.reduce((n, u) => n + (Number(u.passed) || 0), 0)
    return {kind: 'pass', passed, profile: v.profile, summary: v.summary}
  }
  if (!v.ok && r.code !== 0 && r.code !== null) {
    const bad = v.units.filter(u => !u.ok)
    if (!v.units.length || (bad.length && bad.every(ranNoTests))) {
      // Nothing the agent can fix, unless it removed the tests itself.
      const gone = deletedTests(root, since)
      if (gone.length) return {kind: 'fail', names: bad.map(u => `${u.unit} (no tests ran)`), summary: String(v.summary ?? ''), tail: '', extra: `The check ran no tests after this change deleted test files: ${listNames(gone)}.`}
      const said = bad.map(u => String(u.output_tail).split(/\r?\n/).find(l => NO_TESTS.test(l))).find(Boolean)
      return {kind: 'notests', detail: clip((said || String(v.summary ?? '')).trim(), 160)}
    }
    let names = bad.flatMap(u => (Array.isArray(u.failing) ? u.failing : []))
    if (!names.length) names = bad.flatMap(u => namesFromOutput(u.output_tail))
    if (!names.length) names = bad.map(u => `${u.unit} (exit ${u.exit_code})`)
    return {kind: 'fail', names, summary: String(v.summary ?? ''), tail: String(bad[0]?.output_tail ?? '')}
  }
  return {kind: 'unreadable', detail: `exit ${r.code} disagrees with ok=${v.ok}`}
}

function listNames(names, n = 8) {
  if (!names.length) return 'the check failed'
  const shown = names.slice(0, n).join(', ')
  return names.length > n ? `${shown} and ${names.length - n} more` : shown
}

function blockReason(res, attempt) {
  const tail = res.tail.split(/\r?\n/).slice(-15).join('\n').slice(-1200)
  return [
    `throng check failed after the files changed in this turn (block ${attempt} of ${MAX_BLOCKS}). Failing: ${listNames(res.names)}.`,
    res.extra ?? '',
    res.summary ? clip(res.summary, 300) : '',
    tail ? `Output tail:\n${tail}` : '',
    'Keep working: fix the cause, then stop again and the check reruns. Do not delete, skip or weaken tests to make them pass. If the failure is not caused by your change, say so plainly.'
  ]
    .filter(Boolean)
    .join('\n\n')
}

// ---------- hook events ----------

function onTurnStart(input) {
  const root = repoRoot(input.cwd || process.cwd())
  if (!root) return null
  const f = fingerprint(root)
  if (!f) return null
  const s = loadState(input.session_id)
  // A turn that ended without a stop this hook allowed (an interrupt, an API
  // error, a prompt that arrived mid-turn) keeps its baseline: its edits have
  // not been checked yet.
  if (!(s.open && s.baseline && s.baseline.root === root)) s.baseline = {root, fp: f.fp, head: f.head, at: Date.now()}
  s.open = true
  saveState(input.session_id, s)
  pruneState()
  return null
}

async function onStop(input) {
  const session = input.session_id
  const root = repoRoot(input.cwd || process.cwd())
  if (!root) return null
  const now = fingerprint(root)
  if (!now) return null
  const s = loadState(session)
  const out = await decide(s, root, now, input)
  if (out?.decision === 'block') {
    if (saveState(session, s)) return out
    return note(`throng: checks fail (${s.lastBlock.names}), but the hook could not save its state in ${stateDir()}, so it cannot count blocked stops. The stop is allowed; run throng check to see the failures.`)
  }
  s.open = false // the turn ends here: the next prompt takes a new baseline
  saveState(session, s)
  return out
}

async function decide(s, root, now, input) {
  const base = s.baseline && s.baseline.root === root ? s.baseline : null
  const changed = base ? now.fp !== base.fp : now.dirty
  if (!changed) return null

  if (input.stop_hook_active && s.lastBlock && s.lastBlock.fp === now.fp) {
    return note(`throng: checks still fail (${s.lastBlock.names}); no edits since the last block, so the stop is allowed. Run throng check to see the failures.`)
  }

  const res = await verify(root, base?.head)
  switch (res.kind) {
    case 'pass':
      s.blocks = 0
      delete s.lastBlock
      return note(`throng: checks passed for this change (${res.passed ? `${res.passed} tests passed, profile ${res.profile}` : res.profile ? `profile ${res.profile}` : clip(res.summary || 'throng check', 160)}).`)
    case 'nochecks':
      return note('throng: no checks found for this repository, so the change was not verified. Add [check.test] run = "..." to throng.toml to turn the guard on.')
    case 'notests':
      return note(`throng: the check ran no tests (${res.detail}), so the change was not verified.`)
    case 'missing':
      return note('throng: the throng CLI was not found on PATH (or THRONG_BIN), so the change was not verified.')
    case 'timeout':
      return note(`throng: the check timed out after ${TIMEOUT_S} s, so the change was not verified. Raise THRONG_HOOK_TIMEOUT or pick a faster profile with THRONG_HOOK_PROFILE.`)
    case 'unreadable':
      return note(`throng: warning, could not read the check result (${res.detail}). The stop is allowed and the change was not verified.`)
    case 'fail': {
      const blocks = Number(s.blocks) || 0
      if (blocks >= MAX_BLOCKS) {
        return note(`throng: checks still fail (${listNames(res.names, 5)}) after ${MAX_BLOCKS} blocked stops in this session. The stop is allowed; run throng check to see the failures.`)
      }
      s.blocks = blocks + 1
      s.lastBlock = {fp: now.fp, names: listNames(res.names, 5)}
      return {decision: 'block', reason: blockReason(res, s.blocks)}
    }
  }
  return null
}

// ---------- Codex install ----------

function codexHome() {
  return env.CODEX_HOME || join(homedir(), '.codex')
}

function editCodexHooks(add) {
  const home = codexHome()
  const file = join(home, 'hooks.json')
  let cfg = {}
  if (existsSync(file)) cfg = JSON.parse(readFileSync(file, 'utf8')) // refuse to overwrite a file we cannot read
  if (!cfg || typeof cfg !== 'object') cfg = {}
  cfg.hooks = cfg.hooks && typeof cfg.hooks === 'object' ? cfg.hooks : {}
  let script = null
  if (add) {
    mkdirSync(join(home, 'hooks'), {recursive: true})
    script = join(home, 'hooks', MARK)
    if (resolve(script) !== resolve(SELF)) copyFileSync(SELF, script)
  }
  const ours = h => String(h?.command ?? '').includes(MARK)
  for (const [event, mode, timeout, status] of [
    ['UserPromptSubmit', 'turn-start', 30, null],
    ['Stop', 'stop', 600, 'throng: verifying the change']
  ]) {
    const groups = (Array.isArray(cfg.hooks[event]) ? cfg.hooks[event] : [])
      .map(g => ({...g, hooks: (Array.isArray(g.hooks) ? g.hooks : []).filter(h => !ours(h))}))
      .filter(g => g.hooks.length)
    if (add) {
      const hook = {type: 'command', command: `node "${script.replace(/\\/g, '/')}" ${mode}`, timeout}
      if (status) hook.statusMessage = status
      groups.push({hooks: [hook]})
    }
    if (groups.length) cfg.hooks[event] = groups
    else delete cfg.hooks[event]
  }
  mkdirSync(home, {recursive: true})
  writeFileSync(file, JSON.stringify(cfg, null, 2) + '\n')
  return {file, script}
}

// ---------- main ----------

async function readStdin() {
  if (process.stdin.isTTY) return ''
  let s = ''
  for await (const chunk of process.stdin) s += chunk
  return s
}

async function main() {
  const arg = process.argv[2]
  if (arg === 'install-codex' || arg === 'uninstall-codex') {
    const {file, script} = editCodexHooks(arg === 'install-codex')
    process.stdout.write(
      arg === 'install-codex'
        ? `Installed the throng Stop hook for Codex in ${file} (script ${script}).\nOpen Codex, run /hooks, and trust the two throng hooks. Codex skips hooks until you trust them.\n`
        : `Removed the throng hooks from ${file}.\n`
    )
    return
  }
  if (env.THRONG_HOOK_DISABLE === '1') return
  const raw = await readStdin()
  let input
  try {
    input = JSON.parse(raw)
    if (!input || typeof input !== 'object') throw new Error('not an object')
  } catch {
    if (arg === 'turn-start') return
    say(note('throng: warning, the Stop hook input was not JSON. The stop is allowed and the change was not verified.'))
    return
  }
  const event = arg || (input.hook_event_name === 'Stop' ? 'stop' : input.hook_event_name === 'UserPromptSubmit' ? 'turn-start' : '')
  if (event === 'turn-start') return void onTurnStart(input)
  if (event === 'stop') return say(await onStop(input))
}

main().catch(e => {
  if (process.argv[2] === 'install-codex' || process.argv[2] === 'uninstall-codex') {
    process.stderr.write(`throng: ${e?.message ?? e}\n`)
    process.exitCode = 1
    return
  }
  // Fail open: a broken guard must never trap the agent.
  if (process.argv[2] !== 'turn-start') say(note(`throng: warning, the Stop hook failed (${clip(String(e?.message ?? e), 160)}). The stop is allowed and the change was not verified.`))
})
