import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'

const out = fileURLToPath(new URL('../../dist/', import.meta.url))
const stage = mkdtempSync(join(tmpdir(), 'throng-pack-'))
try {
  mkdirSync(out, { recursive: true })
  for (const path of ['package.json', 'README.md', 'cli.mjs', '../../review.mjs', '../../coordinates.mjs', '../../coordinates.d.mts', '../../LICENSE']) {
    const name = path.split('/').at(-1)
    const content = readFileSync(new URL(path, import.meta.url), 'utf8').replaceAll('\r\n', '\n')
    writeFileSync(join(stage, name), content)
  }
  chmodSync(join(stage, 'cli.mjs'), 0o755)
  const archive = execFileSync('npm', ['pack', '--ignore-scripts', '--silent'], {
    cwd: stage, encoding: 'utf8', shell: process.platform === 'win32'
  }).trim()
  copyFileSync(join(stage, archive), join(out, archive))
  console.log(join(out, archive))
} finally {
  rmSync(stage, { recursive: true, force: true })
}
