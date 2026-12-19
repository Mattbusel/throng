#!/usr/bin/env node
// throng done-guard: a Stop hook for Claude Code and Codex.
//
// When a turn changed files in a Git repository and `throng check` fails, the
// hook returns its block decision with the failing test names, so the agent
// keeps working, up to THRONG_HOOK_MAX_BLOCKS (3) times per session. Passing
// checks, or a repository with no checks, allow the stop with one line. A check that could
// not run (its tool is not installed) allows the stop with a note, unless the
// turn edited the files that define the check. Anything this hook cannot read
// (no throng CLI, malformed output, a timeout, a crash) allows the stop with a
// warning: it never blocks forever.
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
import {createHash, randomBytes} from 'node:crypto'
import {chmodSync, copyFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, statSync, writeFileSync} from 'node:fs'
import {homedir} from 'node:os'
import {delimiter, isAbsolute, join, resolve} from 'node:path'
import {fileURLToPath} from 'node:url'

const env = process.env
const SELF = fileURLToPath(import.meta.url)
const MARK = 'throng-stop.mjs'
const WIN = process.platform === 'win32'

// Windows looks for a bare program name in the working folder before PATH, so
// a git.exe or throng.exe committed to the repository would run here. Every
// program this hook starts is resolved from absolute PATH entries instead
// (`which`), and child processes inherit this switch for their own lookups.
if (WIN) env.NoDefaultCurrentDirectoryInExePath = '1'

// The absolute path of `name` from the absolute folders on PATH, or null. Never
// the working folder: empty, `.` and other relative PATH entries are skipped.
// Windows: only .com and .exe, the files a spawn without a shell can start.
function which(name) {
  if (isAbsolute(name)) return name
  if (/[\\/]/.test(name)) return resolve(name)
  const exts = WIN ? (/\.(com|exe)$/i.test(name) ? [''] : ['.com', '.exe']) : ['']
  for (let dir of String(env.PATH ?? '').split(delimiter)) {
    dir = dir.trim().replace(/^"(.*)"$/, '$1')
    if (!dir || !isAbsolute(dir)) continue
    for (const ext of exts) {
      const p = join(dir, name + ext)
      try {
        const s = statSync(p)
        if (s.isFile() && (WIN || s.mode & 0o111)) return p
      } catch {
        // not here
      }
    }
  }
  return null
}

const gitBin = () => which('git')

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
  const bin = gitBin()
  if (!bin) return null
  const r = spawnSync(bin, ['-c', 'core.quotepath=off', ...args], {cwd, timeout: 20000, windowsHide: true, maxBuffer: 64 << 20})
  return r.error || r.status !== 0 ? null : r.stdout
}

function repoRoot(cwd) {
  const out = git(cwd, ['rev-parse', '--show-toplevel'])
  const root = out && out.toString('utf8').trim()
  return root || null
}

// HEAD plus the content of every changed, staged or untracked (not ignored)
// file. Equal fingerprints mean the turn changed nothing a check would see.
// `checks` has a digest per changed file that decides how the check runs
// (CHECK_FILE), so a stop can tell which of them the turn itself edited.
function fingerprint(root) {
  const st = git(root, ['status', '--porcelain=v1', '-z', '--untracked-files=all'])
  if (st === null) return null
  const head = git(root, ['rev-parse', '-q', '--verify', 'HEAD'])?.toString('utf8').trim() || null
  const h = createHash('sha256')
  h.update(head ?? 'no-head')
  h.update('\0')
  h.update(st)
  const checks = {}
  const entries = st.toString('utf8').split('\0')
  let seen = 0
  for (let i = 0; i < entries.length; i++) {
    const e = entries[i]
    if (e.length < 4) continue
    if (e[0] === 'R' || e[0] === 'C') {
      // The next entry is the rename source: a check file renamed away counts.
      const src = entries[++i] ?? ''
      if (CHECK_FILE.test(src)) checks[src] = 'moved'
    }
    if (++seen > 5000) break
    const rel = e.slice(3)
    const p = join(root, rel)
    let d
    try {
      const s = statSync(p)
      if (!s.isFile()) d = 'dir'
      else if (s.size > 16 << 20) d = `big:${s.size}:${s.mtimeMs}`
      else d = createHash('sha256').update(readFileSync(p)).digest('hex')
    } catch {
      d = 'missing'
    }
    h.update('\0' + rel + '\0' + d)
    if (CHECK_FILE.test(rel)) checks[rel] = d
  }
  return {fp: h.digest('hex'), dirty: st.length > 0, head, checks}
}

// ---------- per-session state ----------

// The plugin's data folder when there is one, else a per-user folder:
// $XDG_STATE_HOME/throng/stop-hook (~/.local/state/throng/stop-hook), or
// %LOCALAPPDATA%\throng\stop-hook on Windows. Never the shared temp folder,
// where another local user could create the folder first and own what the
// hook reads back.
function stateDir() {
  const base = env.THRONG_HOOK_STATE || env.CLAUDE_PLUGIN_DATA || env.PLUGIN_DATA
  if (base) return join(base, 'stop-hook')
  if (WIN) return join(env.LOCALAPPDATA && isAbsolute(env.LOCALAPPDATA) ? env.LOCALAPPDATA : join(homedir(), 'AppData', 'Local'), 'throng', 'stop-hook')
  return join(env.XDG_STATE_HOME && isAbsolute(env.XDG_STATE_HOME) ? env.XDG_STATE_HOME : join(homedir(), '.local', 'state'), 'throng', 'stop-hook')
}

const UID = typeof process.getuid === 'function' ? process.getuid() : -1
// Ours: not a symlink, and on POSIX owned by this user.
const ours = st => !st.isSymbolicLink() && (WIN || st.uid === UID)

// The state folder, private, or null when it is not safe to use: a symlink,
// not a folder, or owned by another user. A folder of ours that others could
// write is made private again; files others left in it are never read.
function safeStateDir(create) {
  const dir = stateDir()
  try {
    if (create) mkdirSync(dir, {recursive: true, mode: 0o700})
    const st = lstatSync(dir)
    if (!ours(st) || !st.isDirectory()) return null
    if (!WIN && st.mode & 0o077) chmodSync(dir, 0o700)
    return dir
  } catch {
    return null
  }
}

function statePath(dir, session) {
  const id = createHash('sha256')
    .update(String(session || 'no-session'))
    .digest('hex')
    .slice(0, 32)
  return join(dir, `session-${id}.json`)
}

const SHA = /^[0-9a-f]{40}([0-9a-f]{24})?$/
const DIGEST = /^[0-9a-f]{64}$/

// Only the fields this hook writes, each checked: a commit id that is not a
// SHA never reaches git's command line.
function cleanState(s) {
  const out = {}
  if (!s || typeof s !== 'object') return out
  const blocks = Number(s.blocks)
  if (Number.isInteger(blocks) && blocks > 0) out.blocks = Math.min(blocks, 1000)
  if (s.open === true) out.open = true
  const b = s.baseline
  if (b && typeof b === 'object' && typeof b.root === 'string' && DIGEST.test(String(b.fp))) {
    out.baseline = {root: b.root, fp: b.fp, head: SHA.test(String(b.head)) ? b.head : null, at: Number(b.at) || 0}
    if (b.checks && typeof b.checks === 'object') {
      const checks = Object.entries(b.checks).filter(([p, d]) => p.length < 4096 && /^([0-9a-f]{64}|dir|missing|moved|big:\d+:[\d.]+)$/.test(String(d)))
      if (checks.length <= 1000) out.baseline.checks = Object.fromEntries(checks)
    }
  }
  const lb = s.lastBlock
  if (lb && typeof lb === 'object' && DIGEST.test(String(lb.fp))) out.lastBlock = {fp: lb.fp, names: clip(String(lb.names ?? ''), 2000)}
  return out
}

function loadState(session) {
  const dir = safeStateDir(false)
  if (!dir) return {}
  try {
    const p = statePath(dir, session)
    const st = lstatSync(p)
    if (!ours(st) || !st.isFile()) return {}
    return cleanState(JSON.parse(readFileSync(p, 'utf8')))
  } catch {
    return {}
  }
}

// False when the state could not be written. The loop guard's count lives
// here, so a stop must not be blocked unless this succeeds.
function saveState(session, s) {
  const dir = safeStateDir(true)
  if (!dir) return false
  const p = statePath(dir, session)
  const tmp = `${p}.${process.pid}.${randomBytes(6).toString('hex')}.tmp`
  try {
    // 'wx' refuses anything already at that name, a planted symlink included.
    writeFileSync(tmp, JSON.stringify(s), {mode: 0o600, flag: 'wx'})
    renameSync(tmp, p)
    return true
  } catch {
    try {
      rmSync(tmp, {force: true})
    } catch {
      // nothing to remove
    }
    return false
  }
}

function pruneState() {
  const dir = safeStateDir(false)
  if (!dir) return
  try {
    const old = Date.now() - 7 * 864e5
    for (const f of readdirSync(dir)) {
      const p = join(dir, f)
      const st = lstatSync(p)
      if (f.startsWith('session-') && ours(st) && st.isFile() && st.mtimeMs < old) rmSync(p, {force: true})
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
  const script = /\.[cm]?js$/i.test(bin)
  const cmd = script ? process.execPath : which(bin)
  if (!cmd) return Promise.resolve({error: Object.assign(new Error(`${bin} not found on PATH`), {code: 'ENOENT'}), stdout: '', stderr: '', timedOut: false})
  const argv = script ? [resolve(bin), ...args] : args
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
  const ps = which('ps')
  if (!ps) return []
  const r = spawnSync(ps, ['-A', '-o', 'pid=,ppid='], {encoding: 'utf8', timeout: 10000})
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
  if (WIN) {
    const taskkill = which('taskkill') ?? join(env.SystemRoot || 'C:\\Windows', 'System32', 'taskkill.exe')
    spawnSync(taskkill, ['/pid', String(child.pid), '/T', '/F'], {windowsHide: true, stdio: 'ignore'})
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

// Files that decide which check runs, which runner and tool it starts, or what
// that runner prints before any test: package and project manifests, runner
// configuration and scripts (pytest also reads `.pytest.ini` and, from pytest
// 9, `pytest.toml`; jest, vitest and mocha their own config files), throng's
// own config, and Python modules that load before or in place of the runner.
// Any letter case: on Windows and macOS `PYTEST.INI` is the same file to pytest.
const CHECK_FILE =
  /(^|\/)(package\.json|\.npmrc|pyproject\.toml|setup\.py|setup\.cfg|tox\.ini|\.?pytest\.(ini|toml)|noxfile\.py|conftest\.py|sitecustomize\.py|usercustomize\.py|pytest\.py|manage\.py|runtests\.py|Pipfile|requirements[^/]*\.txt|uv\.lock|poetry\.lock|\.python-version|Makefile|GNUmakefile|makefile|throng\.toml|Cargo\.toml|go\.mod|pom\.xml|build\.gradle(\.kts)?|Gemfile|Rakefile|(jest|vitest|vite|mocha|ava|karma|playwright)\.config\.([cm]?[jt]s|json)|\.mocharc(\.[a-z]+)?)$|(^|\/)(bin\/test|\.throng\/config\.toml|_?pytest\/.*)$/i

// A commit as a git revision: a full SHA, else HEAD. Only a checked SHA
// reaches git, and only after --end-of-options.
const rev = c => (typeof c === 'string' && SHA.test(c) ? c : 'HEAD')

const names = out => (out ? out.toString('utf8').split('\0').filter(Boolean) : [])

// Test files deleted since `since` (the turn's starting commit), staged or not.
const deletedTests = (root, since) => names(git(root, ['diff', '--name-only', '-z', '--diff-filter=D', '--end-of-options', rev(since), '--'])).filter(p => TEST_PATH.test(p))

// The files that decide how the check runs (CHECK_FILE) that this turn edited:
// uncommitted ones whose content differs from the turn's start, and ones in
// commits made during the turn. Edits from before the turn do not count.
function editedCheckFiles(root, base, now) {
  const edited = new Set()
  const before = base?.checks
  const cur = now?.checks ?? {}
  if (before) {
    for (const p of new Set([...Object.keys(before), ...Object.keys(cur)])) if (before[p] !== cur[p]) edited.add(p)
  } else {
    for (const p of Object.keys(cur)) edited.add(p) // no turn start recorded: every uncommitted one counts
  }
  if (base?.head && now?.head && base.head !== now.head) {
    for (const p of names(git(root, ['diff', '--name-only', '-z', '--end-of-options', rev(base.head), rev(now.head), '--']))) if (CHECK_FILE.test(p)) edited.add(p)
  }
  return [...edited].sort()
}

async function verify(root, base, now) {
  const since = base?.head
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
  const v = parseJson(r.stdout)
  if (!v) {
    // No check for this repository: none detected or configured, or (0.6) a
    // Python suite too large to run whole (`no check: suite too large, ...`).
    const noCheck = r.code !== 0 && r.stderr.split(/\r?\n/).find(l => /unknown check profile|\bno check\b/i.test(l))
    if (noCheck) return {kind: 'nochecks', detail: clip(noCheck.replace(/^(throng|error):\s*/i, '').trim(), 160)}
    return {kind: 'unreadable', detail: `exit ${r.code}${r.stderr.trim() ? ': ' + clip(firstLine(r.stderr), 160) : ', output was not check JSON'}`}
  }
  if (v.ok && r.code === 0) {
    const passed = v.units.reduce((n, u) => n + (Number(u.passed) || 0), 0)
    return {kind: 'pass', passed, profile: v.profile, summary: v.summary}
  }
  if (!v.ok && r.code !== 0 && r.code !== null && typeof v.unavailable === 'string' && v.unavailable) {
    // The check's runner could not start (its tool or module is missing): no
    // edit to the code can fix that, so the stop is allowed with a note.
    // Unless this turn edited what decides the check or prints before it.
    const tool = clip(v.unavailable, 80)
    const command = clip(String(v.command ?? ''), 160)
    const edited = editedCheckFiles(root, base, now)
    if (edited.length) {
      const u = v.units.find(x => !x.ok)
      return {kind: 'fail', names: [`${u?.unit ?? 'test'} (could not run)`], summary: String(v.summary ?? ''), tail: String(u?.output_tail ?? ''), extra: `The check${command ? ` \`${command}\`` : ''} could not start (${tool} not found) after this change edited ${listNames(edited)}, which decide how the check runs.`}
    }
    return {kind: 'unavailable', tool, command}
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
  if (!(s.open && s.baseline && s.baseline.root === root)) s.baseline = {root, fp: f.fp, head: f.head, at: Date.now(), checks: f.checks}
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

  const res = await verify(root, base, now)
  switch (res.kind) {
    case 'pass':
      s.blocks = 0
      delete s.lastBlock
      return note(`throng: checks passed for this change (${res.passed ? `${res.passed} tests passed, profile ${res.profile}` : res.profile ? `profile ${res.profile}` : clip(res.summary || 'throng check', 160)}).`)
    case 'nochecks':
      return note(
        /unknown check profile/i.test(res.detail)
          ? 'throng: no checks found for this repository, so the change was not verified. Add [check.test] run = "..." to throng.toml to turn the guard on.'
          : `throng: no check ran (${res.detail}), so the change was not verified. Add [check.test] run = "..." to throng.toml to turn the guard on.`
      )
    case 'unavailable':
      return note(`throng: the check${res.command ? ` \`${res.command}\`` : ''} could not run: ${res.tool} is not installed, so the change was not verified. The stop is allowed. Install ${res.tool}, or set your test command in throng.toml: [check.test] then run = "<your test command>".`)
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
