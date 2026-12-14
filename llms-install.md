# Installing the throng MCP server (for Cline and other AI agents)

throng runs a swarm of coding agents on a repository and hands back only changes that passed the repository's real build and tests. The MCP server is the `throng mcp` subcommand of the throng binary (stdio).

## 1. Install the throng binary

Pick one:

- macOS / Linux: `curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh`
- Windows (PowerShell): `irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex`
- Homebrew: `brew install mattbusel/tap/throng`
- Scoop: `scoop bucket add mattbusel https://github.com/Mattbusel/scoop-bucket && scoop install throng`
- Cargo: `cargo install throng`

Check with `throng --version`. If the shell cannot find it, use the full path the installer printed in the config below.

throng needs a model provider: set any provider key the user already has (for example `ANTHROPIC_API_KEY` or `OPENAI_API_KEY`) in the entry's `env`, or run Ollama locally. Do not invent a key.

## 2. Add it to Cline

Add this entry under `mcpServers` in `cline_mcp_settings.json`, keeping any servers already there:

```json
{
  "mcpServers": {
    "throng": {
      "command": "throng",
      "args": ["mcp"],
      "env": {},
      "timeout": 600,
      "disabled": false,
      "autoApprove": []
    }
  }
}
```

Swarm runs take minutes, so keep the long `timeout`. The usual flow is `throng_swarm`, then `throng_status` with `wait_seconds`, then `throng_result`, then `throng_apply` only when the user wants the change. `throng_verify` runs a repository's tests on its own.

## Check that it works

The server shows as connected. Ask Cline to call `throng_verify` on the open repository; it runs the build and tests and reports the result.

## Other clients

Claude Code: `claude mcp add throng -- throng mcp`. Claude Desktop: the `.mcpb` bundle on the latest release. Cursor, VS Code and Windsurf: one-click buttons at https://tools.tensorust.com/mcp#throng
