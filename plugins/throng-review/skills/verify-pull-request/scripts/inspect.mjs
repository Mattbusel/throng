#!/usr/bin/env node
// Check consistency and freshness of a local Throng report. No shell, test command or model calls.
import {readFileSync,statSync} from 'node:fs'
import {execFileSync} from 'node:child_process'
import {pathToFileURL} from 'node:url'
import {resolve} from 'node:path'
import {changed,validate} from './review.mjs'

function requireEvidence(ok,message) { if(!ok) throw Error(message) }
const object=v=>v && typeof v==='object'&&!Array.isArray(v)

export function inspectReport(r,base='origin/main',cwd=process.cwd()){
  const git=(...args)=>execFileSync('git',args,{cwd,encoding:'utf8',timeout:15000,maxBuffer:2**20,stdio:['ignore','pipe','pipe']}).trimEnd()
  requireEvidence(object(r)&&r.stable===true,'Missing or unstable checkout')
  const head=git('rev-parse','HEAD')
  const from=git('merge-base',git('rev-parse','--verify','--end-of-options',base+'^{commit}'),head)
  requireEvidence(head===r.head&&from===r.from,'Stale commit or merge base')
  requireEvidence(!git('status','--porcelain','--untracked-files=normal'),'Working tree changed')
  const diff=git('diff','--src-prefix=a/','--dst-prefix=b/','--ignore-submodules=none','--no-color','--no-ext-diff','--no-textconv','--no-renames',from,head,'--')
  const loc=changed(diff)
  requireEvidence(loc.size&&Buffer.byteLength(diff)<=80000&&!/^(Binary files |GIT binary patch|Subproject commit |[+-]Subproject commit |[+-]{3} ")/m.test(diff),'Unsupported patch')
  requireEvidence(Array.isArray(r.reviewers)&&r.reviewers.length===2&&object(r.lines),'Incomplete reviewers or locations')
  requireEvidence(typeof r.test?.passed==='boolean'&&!(r.test.passed&&r.test.error!=null),'Invalid test result')
  const counts=[0,0]
  const roles=new Set()
  for(const v of r.reviewers){
    requireEvidence(object(v)&&['claude','codex'].includes(v.agent)&&typeof v.role==='string'&&v.role.trim()&&!roles.has(v.role)&&!('error' in v)&&Number.isSafeInteger(v.count)&&v.count>=0,'Invalid or missing reviewer')
    roles.add(v.role)
  }
  let blockers=0,advisories=0
  for(const [key,items] of Object.entries(r.lines)){
    requireEvidence(loc.has(key)&&Array.isArray(items)&&items.length>0,'Invalid line group')
    const split=key.lastIndexOf(':')
    for(const f of items){
      requireEvidence(object(f),'Invalid finding')
      const idx=r.reviewers.findIndex(v=>v.role===f.role&&v.agent===f.agent)
      requireEvidence(idx>=0,'Finding has no matching review')
      validate(JSON.stringify({findings:[{...f,path:key.slice(0,split),line:Number(key.slice(split+1))}]}),loc)
      counts[idx]++
      if(f.priority==='P1') blockers++
      else advisories++
    }
  }
  requireEvidence(counts.every((n,i)=>n===r.reviewers[i].count),'Finding count mismatch')
  const verdict=blockers||!r.test.passed?'BLOCK':'PASS'
  requireEvidence(r.verdict===verdict,'Verdict contradicts evidence')
  requireEvidence(head===git('rev-parse','HEAD')&&!git('status','--porcelain','--untracked-files=normal'),'Checkout changed during validation')
  return {head,from,verdict,blockers,advisories}
}
if(process.argv[1]&&import.meta.url===pathToFileURL(resolve(process.argv[1])).href){
  try{
    const [path,base]=process.argv.slice(2)
    if(!path||process.argv.length>4)throw Error('Usage: node inspect.mjs REPORT.json [BASE]')
    const stat=statSync(path)
    requireEvidence(stat.isFile()&&stat.size<=4*1024*1024,'Expected a regular report file up to 4 MiB')
    const result=inspectReport(JSON.parse(readFileSync(path,'utf8')),base)
    console.log(JSON.stringify(result))
    process.exitCode=result.verdict==='PASS'?0:3
  }catch{console.error('INCOMPLETE: check report structure, base, commit, findings and working tree.');process.exitCode=2}
}
