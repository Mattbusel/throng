---
name: throng
description: Use the throng tools to verify work with the repo's real build and tests before calling anything done, and to hand hard or parallelizable coding tasks to a throng swarm that returns only a verified patch.
---

# Using throng from Claude Code

throng is a local Rust engine plus agent swarm (https://github.com/Mattbusel/throng). Its MCP tools run builds and tests through a content-addressed cache, so re-checking unchanged code is instant.

- Before you tell the user a code change is done, call `throng_verify` on the repo. If it fails, fix it or say plainly that it fails. Do not claim done on a red check.
- For a task that splits into independent pieces, or a hard bug where several attempts raise the odds, call `throng_swarm` (pattern `map` with items, or `fanout`) instead of grinding alone, then `throng_status` with wait_seconds and `throng_result`.
- `throng_apply` writes a swarm's verified change into the working tree. Ask the user first.
- `throng_knowledge` shows what swarms learned about this repo, with each lesson's measured effect.
- If the tools are missing, the throng binary is not installed: `brew install mattbusel/tap/throng`, `cargo install throng`, or `curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh`.
