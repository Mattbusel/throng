/**
 * Iterate actual rows of a single-file unified patch, including partial host API hunks.
 * The iterator does not assert completeness or validate the patch against a commit.
 */
export function* patchCoordinates(patch) {
  if (typeof patch !== 'string') throw new TypeError('expected a file patch')
  let left = 0, right = 0, oldLine = 0, newLine = 0
  let cursor = 0
  while (cursor < patch.length) {
    const end = patch.indexOf('\n', cursor)
    const row = patch.slice(cursor, end === -1 ? patch.length : end).replace(/\r$/, '')
    cursor = end === -1 ? patch.length : end + 1
    if (row.startsWith('@@')) {
      left = right = 0
      const h = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(row)
      if (!h) continue
      oldLine = Number(h[1])
      newLine = Number(h[3])
      left = Number(h[2] ?? 1)
      right = Number(h[4] ?? 1)
      if ((left && !oldLine) || (right && !newLine) ||
          !Number.isSafeInteger(oldLine + left) || !Number.isSafeInteger(newLine + right)) {
        left = right = 0
      }
      continue
    }
    if ((!left && !right) || row.startsWith('\\')) continue
    if (row.startsWith('+') && right) {
      right--
      yield { type: 'added', oldLine: null, newLine: newLine++ }
    } else if (row.startsWith('-') && left) {
      left--
      yield { type: 'removed', oldLine: oldLine++, newLine: null }
    } else if ((row.startsWith(' ') || row === '') && left && right) {
      // diff.suppressBlankEmpty drops the prefix on empty context lines.
      left--
      right--
      yield { type: 'context', oldLine: oldLine++, newLine: newLine++ }
    } else {
      left = right = 0
    }
  }
}
