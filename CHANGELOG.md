# Changelog

Release notes come from this file: the release job publishes the section whose heading matches the tag (`## 0.2.0` for `v0.2.0`).

## Unreleased

- Run on Linux and macOS. Each engine job leads its own session; stop and timeout kill the whole process tree.
- Keep Unix jobs off the screen: no DISPLAY or Wayland, no session bus, no-op `xdg-open`, `open` and `$BROWSER`.
- Read CPU topology and free memory on Linux (sysfs, /proc, cgroup limits) and macOS (sysctl, Mach).
- Build a lean CLI with `cargo install throng --no-default-features`: no Tauri, no webview libraries. `throng serve` still serves the web UI.
- Ship 7 binaries on every `v*` tag: Linux x86_64 and aarch64 (static musl), Linux desktop x86_64, macOS Intel and Apple Silicon, Windows x64 and ARM64.
- Install in one line with `install.sh` or `install.ps1`. Both check the sha256.
- Test every push on Linux, Windows and macOS.

## 0.1.0

- Baseline: verification engine, agent harness, desktop app, MCP server, local bridge.
