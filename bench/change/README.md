# 21,534 edits across 1,567 files

Throng finished the 16-name job in **152 ms** at the median, the fastest of the four workflows in this run. Each workflow produced the same Git diff as a separate Python implementation. Fastmod led on a single name. Ripgrep with parallel GNU sed led on four.

| Names | Whole-word edits | Files changed | Throng | fastmod | ripgrep + sd | ripgrep + sed |
|---:|---:|---:|---:|---:|---:|---:|
| 16 | 21,534 | 1,567 | **152.4 ms** | 847.5 ms | 1,836.4 ms | 175.7 ms |
| 4 | 10,443 | 1,033 | 114.0 ms | 203.2 ms | 552.1 ms | **87.4 ms** |
| 1 | 4,361 | 705 | 133.5 ms | **56.6 ms** | 225.5 ms | 77.3 ms |

[Raw timings, commands, run order and patch hashes](results.json) · [Reproduction script](compare.py) · [CLI usage](../../docs/change.md)

## What was measured

The input is the [Rust 1.90.0 source archive](https://github.com/rust-lang/rust/tree/1.90.0), with 34,249 tracked Rust files. These are illustrative renames on a disposable copy. Throng skipped nine binary or invalid UTF-8 paths. The large run changed 19,762 lines. The definition of `TyCtxt` in `compiler/rustc_middle/src/ty/context.rs` and its import in `compiler/rustc_ast_lowering/src/expr.rs` both became `CompilerTypeContext`. All three workloads use whole-word text substitution, including comments and strings. Timing covers the shell command, child processes, search and file writes. It excludes cloning, validation, restore, compilation and model inference. No prebuilt Throng index was used.

Throng and the ripgrep + sed pipeline search once per batch. The sed pipeline runs up to eight processes and all substitution rules on matching files. Fastmod and ripgrep + sd run one substitution per mapping, so larger batches incur repeated searches. The timings describe these exact commands. They do not measure language-aware refactoring, general coding agents, bug detection, or production readiness. The edited Rust compiler tree was checked for patch equality only.

Each workflow had one warm-up and eight measured runs per workload, rotating execution order. Git was used to restore a disposable clone between trials. All 96 timed patches and 12 warm-ups matched the independently prepared Git diff for each workload, including modes and blob IDs. Results are sensitive to CPU scheduling and filesystem activity. On this host the 16-name Throng runs varied from 116 to 252 ms. The fastest median is a local result, with overlapping individual times.

A separate syntax-aware run in a copy of Throng changed 251 `WorkspaceState` references to `WorkspaceSnapshot` in 43 files, preserved a comment and passed `cargo check --locked --offline --no-default-features -p throng`. Its compile time is excluded from the speed table.

## Reproduce on Linux

The recorded machine ran Linux x86-64 with nine logical CPUs available on AMD EPYC 9V74, a warmed tmpfs checkout, Git 2.56.1, Rust 1.100.1, ripgrep 15.2.0, sd 1.0.0, fastmod 0.4.4 and GNU sed 4.9. Use Bash, GNU xargs, Python 3.10+, Git, Cargo, ripgrep, fastmod and sd. Run from this branch's root with a few GB free under the temporary directory. The CLI identifies itself with the parent workspace version. Build this branch to include the new commands.

```bash
CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --locked --release --no-default-features -p throng
export PATH="$PWD/target/release:$PATH"
work=$(mktemp -d)
mkdir "$work/rust"
curl -fL https://codeload.github.com/rust-lang/rust/tar.gz/refs/tags/1.90.0 -o "$work/source.tar.gz"
echo "0ff08601905285ee5d1946b3ccca492b9889b0d6ac9f3d40757abbe5c1c41a25  $work/source.tar.gz" | sha256sum -c -
tar -xzf "$work/source.tar.gz" --strip-components=1 -C "$work/rust"
git -C "$work/rust" init -q
git -C "$work/rust" -c core.autocrlf=false add -f .
git -C "$work/rust" -c user.name=Benchmark -c user.email=benchmark@example.invalid commit -qm "Rust 1.90.0 source"
python3 bench/change/compare.py "$work/rust" "$work/timings.json" --rounds 8
```

The script clones the supplied repository into a temporary directory and writes only to that clone and the output path. Use a trusted local copy of the archive. The expected Git tree is `01bb3c42fb61d9c8c6d769e30b262377982fd363`.
