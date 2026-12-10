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
- Chat first in every UI (desktop app, browser, VS Code): talk to the lead, review verified change sets, apply or discard. The swarm views stay one click away.
- Add `session.files` to the bridge for `@file` completion.
- Select a scripted model in end-to-end tests with `THRONG_TEST_SCRIPT=<json>` on `throng serve`.
- Test the VS Code extension in a real editor on every push (activation, commands, webviews, a chat turn).
- Ship the VS Code extension per platform with the binary inside (win32, linux and darwin, x64 and arm64), plus a universal VSIX.

## 0.1.0

- Baseline: verification engine, agent harness, desktop app, MCP server, local bridge.
