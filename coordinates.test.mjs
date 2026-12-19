import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { patchCoordinates } from './coordinates.mjs'

test('actual git diff with omitted context prefix, file headers, no final newline', t => {
  const cwd = mkdtempSync(join(tmpdir(), 'coordinates-test-'))
  t.after(() => rmSync(cwd, {force:true, recursive:true}))
  const git = (...args) => execFileSync('git', ['-c','core.autocrlf=false', ...args], {cwd, encoding:'utf8'})
  git('init', '-q')
  const file = join(cwd, 'a')
  writeFileSync(file, 'foo\n\nbar')
  git('add', 'a')
  writeFileSync(file, 'foo\n\nbaz')
  const patch = git('-c','diff.suppressBlankEmpty=true','diff')
  assert.match(patch, / foo\n\n-bar/)
  assert.deepEqual([...patchCoordinates(patch)], [
    {type:'context', oldLine:1, newLine:1},
    {type:'context', oldLine:2, newLine:2},
    {type:'removed', oldLine:3, newLine:null},
    {type:'added', oldLine:null, newLine:3}
  ])
})

test('CRLF, incomplete host hunks and zero-length ranges', () => {
  const patch = '@@ -1,2 +0,0 @@\r\n---foo\r\n-bar\r\n@@ -4,0 +3,2 @@\r\n+++foo\r\n'
  assert.deepEqual([...patchCoordinates(patch)], [
    {type:'removed',oldLine:1,newLine:null},
    {type:'removed',oldLine:2,newLine:null},
    {type:'added',oldLine:null,newLine:3}
  ])
})

test('malformed rows, metadata and trailing separators never gain coordinates', () => {
  assert.deepEqual([...patchCoordinates('@@ -1 +1 @@\n same\n\n+++ b/second\n@@ -100 +0,2 @@\n+a\n+b')], [
    {type:'context',oldLine:1,newLine:1}
  ])
})
