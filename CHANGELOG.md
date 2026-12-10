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
- Fix checks that reported another state's test results. With the build-dir layout of newer cargo (seen on 1.100), new build slots hard-linked the workspace's own test binaries from slot 0, so a build in one slot rewrote the binary another slot ran. Slots now share only external dependency artifacts, slot folders made by older versions are rebuilt, and cached results from older versions are dropped.
- Refuse to build a workspace state whose files changed on disk since it was taken, instead of testing the new content under the old state's name.

## 0.1.0

- Baseline: verification engine, agent harness, desktop app, MCP server, local bridge.
