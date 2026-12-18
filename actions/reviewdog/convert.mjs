// Convert Throng review.mjs output to a reviewdog DiagnosticResult.
// Only read the reviewed findings. Never print test logs, prompts or raw JSON.
import {readFileSync, realpathSync, statSync} from 'node:fs'
import {isAbsolute, relative, resolve, sep} from 'node:path'
import {pathToFileURL} from 'node:url'

function requireValid(ok) {
  if (!ok) throw Error('Invalid, incomplete or stale Throng review')
}

export function diagnostics(report, expectedHead) {
  requireValid(/^[a-f0-9]{40}$/.test(expectedHead) && report?.head === expectedHead)
  requireValid(report.stable === true && ['PASS','BLOCK'].includes(report.verdict))
  requireValid(typeof report.test?.passed === 'boolean')
  requireValid(Array.isArray(report.reviewers) && report.reviewers.length === 2)
  const remaining = new Map()
  for (const r of report.reviewers) {
    requireValid(!r.error && Number.isSafeInteger(r.count) && r.count >= 0)
    requireValid(['codex','claude'].includes(r.agent) && typeof r.role === 'string')
    const key = r.agent + ':' + r.role
    requireValid(!remaining.has(key))
    remaining.set(key, r.count)
  }
  requireValid(report.lines && typeof report.lines === 'object' && !Array.isArray(report.lines))
  const result = {source:{name:'Throng'}, diagnostics:[]}
  let blocking = !report.test.passed
  for (const [key, findings] of Object.entries(report.lines)) {
    const match = /^([A-Za-z0-9_.@+ /-]+):([1-9][0-9]{0,8})$/.exec(key)
    requireValid(match && !match[1].split('/').some(part => ['', '.', '..'].includes(part)))
    requireValid(Array.isArray(findings) && findings.length > 0)
    const messages = new Set()
    let error = false
    for (const f of findings) {
      const reviewer = f.agent + ':' + f.role
      requireValid(remaining.get(reviewer) > 0)
      remaining.set(reviewer, remaining.get(reviewer) - 1)
      requireValid(['P1','P2'].includes(f.priority) && typeof f.reason === 'string' && f.reason.length <= 1000)
      // Keep messages on one annotation line even when a model quotes a command.
      const message = f.reason.replace(/[\x00-\x1f\x7f-\x9f\u2028\u2029]+/gu, ' ')
        .replaceAll('%',' percent ').replaceAll('::',': :').trim()
      requireValid(message)
      messages.add(f.priority + ' (' + f.agent + ') ' + message)
      error ||= f.priority === 'P1'
    }
    blocking ||= error
    result.diagnostics.push({
      message: [...messages].join(' | '), severity: error ? 'ERROR' : 'WARNING',
      location: {path:match[1], range:{start:{line:Number(match[2]), column:1}}}
    })
  }
  requireValid([...remaining.values()].every(n => n === 0))
  requireValid(report.verdict === (blocking ? 'BLOCK' : 'PASS'))
  return result
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  try {
    const path = realpathSync(process.argv[2])
    const rel = relative(realpathSync(process.cwd()), path)
    requireValid(!isAbsolute(rel) && rel.split(sep)[0] !== '..')
    const info = statSync(path)
    requireValid(info.isFile() && info.size <= 4 * 1024 * 1024)
    const report = JSON.parse(readFileSync(path, 'utf8'))
    const result = diagnostics(report, process.argv[3])
    console.log(JSON.stringify(result))
    if (report.verdict === 'BLOCK') process.exitCode = 3
  } catch {
    console.error('No annotations produced. Check the report format, verdict, paths and head SHA.')
    process.exitCode = 2
  }
}
