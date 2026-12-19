#!/usr/bin/env node
import { fileURLToPath } from 'node:url'

// npm links bin entries on Unix. Point the runner at its canonical entry path.
process.argv[1] = fileURLToPath(new URL('./review.mjs', import.meta.url))
await import('./review.mjs')
