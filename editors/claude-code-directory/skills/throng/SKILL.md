---
name: throng
description: Use the throng CLI to verify work with the repo's real build and tests before calling anything done, and to hand hard or parallel coding tasks to a swarm that returns only a verified patch.
---

# Using throng from Claude Code

throng (https://github.com/Mattbusel/throng) is a local Rust engine plus an agent swarm. Its checks go through a content-addressed cache, so re-checking unchanged code is instant.

- Before you tell the user a code change is done, run `throng check --repo .` and read the final PASS or FAIL line. If it fails, fix it or say plainly that it fails. Do not claim done on a red check.
- For a task that splits into independent pieces, or a hard bug where several attempts raise the odds, run `throng run --repo . --provider claude-code --model sonnet --agents 3 --goal "<goal>"` and review its verified diff before applying it.
- For the throng tools inside Claude Code itself (swarm status, knowledge, apply), the user can add the MCP server once: `claude mcp add throng --scope user -- throng mcp`.
- If `throng` is not installed, point the user to https://github.com/Mattbusel/throng#install.
