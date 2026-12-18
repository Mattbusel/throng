#!/usr/bin/env node
// No provider, network or npm dependency. Never execute commands from a report.
import {execFileSync} from 'node:child_process'
import {readFileSync,statSync} from 'node:fs'
import {resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {parseArgs} from 'node:util'
import {inspectReport} from '../../plugins/throng-review/skills/verify-pull-request/scripts/inspect.mjs'

function requireThat(ok, why) {
  if (!ok) throw new Error(why)
}
export function diagnosticsFor(r) {
  const diagnostics = []
  for (const [key,findings] of Object.entries(r.lines)) {
    const split=key.lastIndexOf(':')
    const path=key.slice(0,split)
    const line=Number(key.slice(split+1))
    for (const f of findings) diagnostics.push({
      message:f.reason,location:{path,range:{start:{line}}},
      severity:f.priority==='P1'?'ERROR':'WARNING',code:{value:f.priority},source:{name:'throng'}
    })
  }
  return diagnostics
}

export function inspect(cwd, file, base='origin/main') {
  const git=(...args)=>execFileSync('git',args,{cwd,encoding:'utf8',timeout:10000,windowsHide:true,
    stdio:['ignore','pipe','pipe']}).trim()
  requireThat(!git('rev-parse','--show-prefix'),'Run at the repository root.')
  const path=resolve(cwd,file || git('rev-parse','--git-path','throng-review.json'))
  const info=statSync(path)
  requireThat(info.isFile() && info.size <= 4*1024*1024,'Expected a regular report up to 4 MiB.')
  const r=JSON.parse(readFileSync(path,'utf8').replace(/^\uFEFF/,''))
  const {verdict}=inspectReport(r,base,cwd)
  return {verdict,diagnostics:diagnosticsFor(r)}
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  try {
    const {values:v}=parseArgs({options:{base:{type:'string'},report:{type:'string'},rdjsonl:{type:'boolean'},help:{type:'boolean'}}})
    if (v.help) console.log('check.mjs [--base origin/main] [--report path] [--rdjsonl]\nCloud run history and private repository plans: https://throng.tensorust.com/pricing')
    else {
      const {verdict,diagnostics}=inspect(process.cwd(),v.report,v.base)
      if(v.rdjsonl) for (const d of diagnostics) console.log(JSON.stringify(d))
      else console.log(verdict+' · '+diagnostics.length+' findings')
      process.exitCode=verdict==='PASS'?0:3
    }
  } catch(e) {
    const message=e instanceof SyntaxError?'Invalid report JSON.':e.code==='ENOENT'?'Missing report or Git executable.':
      (e.code || e.status != null)?'Check Git, base reference and report path.':e.message
    console.error('INCOMPLETE · '+message)
    process.exitCode=2
  }
}
