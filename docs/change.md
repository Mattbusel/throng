# Cross-file changes in Throng

Inspect an identifier, preview a replacement, then add `--apply` when the plan is right. Everything runs locally in the native CLI. The default scope is tracked Rust files under the current directory in a trusted Git worktree.

```sh
cargo build --release --locked --no-default-features -p throng
export PATH="$PWD/target/release:$PATH"
throng impact --code-only WorkspaceState
throng change --code-only WorkspaceState=WorkspaceSnapshot
# Example for a disposable branch with exactly 251 matching code identifiers
throng change --code-only WorkspaceState=WorkspaceSnapshot --expect 251 --apply
git diff --stat
cargo check --locked --no-default-features -p throng
```

The first two commands that invoke Throng are read-only. The last edits files in place without staging them in Git. Use the count from your own preview. A mismatched `--expect` stops the command before any writes. Inspect the diff and run the relevant build and tests.

## Scope and semantics

- Pass several `Old=New` pairs to change them simultaneously in one search. A swap like `Left=Right Right=Left` uses the original text. Specify `--repo PATH`, `--ext rs,py,ts` or `--json` for other roots, extensions or machine-readable results. JSON contains the first matching line per file and the total match count.
- Default matching uses whole words, including comments and strings. Names use ASCII letters, digits and underscores and cannot begin with a digit. Each source and destination must be unique. A name already used elsewhere can still collide.
- `--code-only` selects tree-sitter identifier nodes in candidate files using Throng's grammars. This covers Rust, Python, JavaScript, TypeScript/TSX, Go, Java, C and C++. An unsupported grammar or a syntax error in a candidate file aborts that operation. Same-spelled identifiers in different scopes can both change. Macro text, dynamic references and generated code may need separate work. No binding or type resolution is performed.
- The scan skips untracked files, symlinks, guarded secret paths, binary and invalid UTF-8 content and files over 32 MiB. The report counts skipped tracked paths. Tracked files missing on disk cause an error. Use a full checkout. Plan memory grows with the matched files.
- Throng stages temporary files alongside the originals, preserves file permissions and rechecks file bytes before replacement. Each rename is atomic per file. On a publication error it tries to restore peers, reporting conflicts rather than overwriting subsequent edits. A crash or power loss can leave a partial batch. Avoid concurrent writers and use a clean branch. No undo history is created.

## Pull request context

```sh
node review.mjs --base origin/main --context OldName,NewName --ext rs -- cargo test
```

This optional flag invokes `throng impact` on the committed checkout before the two reviews. It supplies both reviewers with up to 32 unchanged files and 12,000 JSON bytes of reference context. Each entry contains a path, line number and sample. Findings must still point to an added line. This is a targeted reference search, with no claim of complete dependency coverage. Only enable it if your chosen providers may receive the additional snippets. Redaction is best effort. Review works without this flag or the new native command.

## Verification

```sh
cargo test --release -p throng-harness --locked --lib change::tests
THRONG_TEST_NATIVE=1 node --test review*.test.mjs
```

The native Node integration test uses fixture reviewers and checks that both receive an unchanged caller. See the [change benchmark](../bench/change/README.md) for the separate large-tree text workload.
