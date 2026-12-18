# Obsidian vaults

throng can learn from an Obsidian vault (a folder of Markdown notes with YAML
frontmatter, `[[wikilinks]]`, `#tags` and usually an index note such as
`00 Home.md`) and, if you allow it, write what it learns back into it.

## Restore a vault after an update

With Throng CLI 0.5.20 or later on PATH, point Throng at the existing folder containing your Markdown notes. In PowerShell, replace the example path with your own.

```powershell
throng vault set "C:\Notes\My Vault"
throng vault status
```

This saves the folder in your user config across restarts and updates. Pass all folders in one command to keep multiple vaults. If write-back is enabled, it targets the first folder. Restart running Throng sessions or reload the editor window. Check the path and note count before continuing.

For a temporary additional folder in PowerShell, use `$env:THRONG_VAULT = 'C:\Notes\My Vault'`. The Command Prompt syntax `set "NAME=value"` does not export an environment variable in PowerShell.

## Configure

In your **user** config (`%APPDATA%\throng\config.toml` or `~/.config/throng/config.toml`):

```toml
[vault]
paths = ["C:/path/to/vault"]
write = false            # default; true lets throng write lessons into the vault
write_dir = "throng"     # the only folder inside the vault throng ever writes to
max_context_tokens = 1500
```

`THRONG_VAULT` adds paths (separated by the OS path separator).

**Security:** the whole `[vault]` section is read only from the user config and
the environment. A repository's `.throng/config.toml` that sets it is ignored,
with a one-line notice, so a repo cannot make throng read arbitrary folders and
send them to a model.

## What is read

Every `.md` file except `.obsidian/`, `.trash/` and other dot folders, symlinks,
files over 200 KB, and the `write_dir` folder. Each note is parsed for its
title (file stem), frontmatter `tags` and `aliases`, inline `#tags`, headings,
and outgoing links (`[[Note]]`, `[[Note|alias]]`, `[[Note#Heading]]`), plus
backlinks. A BM25 index weights title, aliases, tags, headings and body. The
parsed notes are cached in throng's data dir (`vault/index-*.json`) keyed by
(path, mtime, size), so re-indexing a big vault only parses changed files.

## Retrieval and injection

For a task, `Vault::context(task, scope_files, budget)` returns the BM25 hits,
one hop along wikilinks from the top 3 (scored lower), and matching notes the
index note links to. Each note contributes its most relevant section (by
heading), not the whole note, within the token budget, with its vault-relative
path. Every excerpt passes through the secret redactor before it leaves the
machine.

The excerpts go into the per-agent part of the task under **"From your notes"**,
after the shared prompt prefix (which stays byte-identical across agents, so
prompt caching still works), for every pattern and for Claude Code workers.
Agents also get read-only `vault_search(query)` (top 10: path, title, best
excerpt) and `vault_read(path)` (one redacted, size-capped note). The MCP server
exposes them as `throng_vault_search` and `throng_vault_read`. Claude Code
workers use `throng vault search` / `throng vault read`.

## Measured, not trusted

Each retrieved note is a candidate lesson with source `vault:<path>`. It is
shown most of the time and withheld at random (25%); its score is the
difference in success rate between agents that saw it and agents that did not,
measured from the verification engine's results. Notes that measurably hurt are
no longer injected (the note itself is never edited). `throng knowledge` (and
the MCP `throng_knowledge` tool) lists the notes that help or hurt, with counts.

## Write-back (`write = true`)

After a run, lessons the mirror scored as helpful, or that came with verified
engine evidence (the run verified and the lesson's files were part of the
change), are written under `<vault>/<write_dir>/`:

- one idea per note, file name from a short title;
- frontmatter: `tags: [throng, lesson, <repo>]`, `source_run`, `verified: true`,
  `created`, `score`;
- a body with the lesson, the evidence (run id, tests that passed) and
  `[[wikilinks]]` to the project note `<write_dir>/<repo>.md` and to the vault
  notes the lesson came from;
- `<write_dir>/<repo>.md` lists the project's lessons; `<write_dir>/throng Index.md`
  gets one line per new note.

A lesson with the same title or more than 80% token overlap with an existing
throng note updates that note instead. Writes are atomic (temp file + rename).
Nothing outside `write_dir` is ever created or modified, and `write_dir` must be
a relative folder (`..` and absolute paths are refused).

## Commands

```
throng vault status [--repo .]   paths, notes, index age, notes injected, helped/hurt, notes written
throng vault search "<query>"
throng vault read "<path>"
throng knowledge [--repo .]      lessons and vault notes with measured effect
```
