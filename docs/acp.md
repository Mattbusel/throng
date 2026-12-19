# throng in Zed, JetBrains and other ACP editors

`throng acp` runs throng as an [Agent Client Protocol](https://agentclientprotocol.com) (ACP) agent. Editors that host ACP agents (Zed, JetBrains IDEs and other ACP clients) start it and talk to it over stdin and stdout.

Status: **Experimental** in 0.6.0. The protocol flow (initialize, new session, prompt, tool calls with diffs, permission prompts, cancel) is tested in CI against a scripted model, and the registry entry passes the ACP registry's own validator and auth check.

## What you get

- **Verified mode by default.** Each editor thread is a throng session on the folder you opened. A turn's change counts as verified only when the checks pass on it. Under the default apply policy (`best`) a change that is not verified is still written to your files as the turn's best attempt, and the turn's line says so; with `[session] apply = "verified"` in your config only verified changes are written.
- **What the editor shows.** The answer streams in as text. Every tool call (read, edit, check, run) appears as an entry, and edits carry their diffs. The todo list appears as the plan, and the hand-back check appears as its own entry.
- **One outcome line at the end of every turn:**
  - `throng: verified. Applied calc.py. Check: PASS test ...` The tests passed on the change, and the change is in your files.
  - `throng: not verified. ... Written to your files as throng's best attempt, not verified: calc.py.` The check failed or did not vouch for the change, and the turn's best attempt is in your files (apply policy `best`). It is never one that makes a test fail that passes without it.
  - `throng: not verified. ... Your files were not changed; the edits to calc.py stay in throng's workspace.` No attempt could be written (or `apply = "verified"`). In `ask` mode you can still choose **Apply anyway**; the line then names the files that were applied.
  - `throng: no change. No files were edited.` If a check ran, its result follows.

  Clients can also read the outcome from the prompt response, in `_meta.throng.outcome` (`verified`, `not_verified` or `no_change`). It comes from the turn's verdict: `verified` only for a `verified_change`. `_meta.throng.verdict` carries the whole verdict (schema `throng.verdict/1`, see [DETAILS.md](DETAILS.md#exit-codes-and-the-verdict)).
- **Modes.** Pick one in the editor's mode menu:
  - `verified` (the default).
  - `ask`: edits wait until you approve applying them, and commands that are not on the read-only list ask first. A change whose checks pass is offered as **Apply** (checks pass); it is `verified` once you apply it, and stays `not verified` (pending) if you keep it unapplied.
  - `plan`: read-only.
- **Permission prompts.** When throng would ask you something, the editor shows a permission prompt: running a command in ask mode, applying edits in ask mode, or a question with choices.
- **Stop.** Stopping the turn in the editor interrupts throng at once.

## Install from the ACP registry

Once throng is listed in the [ACP registry](https://github.com/agentclientprotocol/registry), there is nothing to configure:

- **Zed:** run `zed: acp registry` from the command palette (or open agent settings, go to **External Agents**, click **Add Agent**, then **Install from Registry**), and pick **throng**.
- **JetBrains IDEs:** open the AI Chat tool window, click **More Agents**, select **throng** and click **Install**. You do not need a JetBrains AI subscription to use ACP agents.

The registry downloads the throng release archive for your platform and runs `throng acp`.

## Manual setup (until the listing is live)

1. Install throng (see the README: the install script, `brew`, `scoop` or `cargo install throng --locked --no-default-features`), then run `throng doctor` in a terminal to check that it finds a model.
2. Add throng to your editor.

**Zed:** open agent settings, go to **External Agents**, click **Add Agent**, then **Add Custom Agent**. Then add this to `settings.json`:

```json
{
  "agent_servers": {
    "throng": {
      "type": "custom",
      "command": "throng",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

**JetBrains IDEs:** open the AI Chat tool window, open the menu in its upper-right corner and choose **Add Custom Agent**. This opens `~/.jetbrains/acp.json`:

```json
{
  "default_mcp_settings": {},
  "agent_servers": {
    "throng": {
      "command": "/path/to/throng",
      "args": ["acp"],
      "env": {}
    }
  }
}
```

**Any other ACP client:** the command is `throng acp`.

If `throng` is not on the `PATH` the editor sees, use the full path. On Windows that is `C:\Users\<you>\AppData\Local\Programs\throng\throng.exe` after the install script.

## Choosing the model

throng uses the same model it uses in the terminal. That is `[models] lead` in your config if you set it. Otherwise it detects one: an API key in the environment, then a signed-in Claude Code (your Claude plan, no key), then a running Ollama, then Codex signed in with ChatGPT (your ChatGPT plan, no key; Experimental). Codex is picked only when none of the others is available, and the first time it is, throng prints a one-line notice on stderr (in Zed, `dev: open acp logs` shows it) saying that prompts and repository content now go to OpenAI. `throng doctor` shows which model it picked and why.

To pin a model for the editor, add it to the arguments, for example `"args": ["acp", "--model", "claude-code/sonnet"]`. Use `--mode ask` or `--mode plan` to change the starting mode.

If throng finds no model, the editor offers a sign-in step, **Set up a model in a terminal**. It runs `throng --setup`, which prints the doctor report and lets you choose your Claude plan, your ChatGPT plan through Codex (Experimental), an API key or Ollama. Then start a new thread.

## Not supported yet

- Images in prompts. Text, file links and embedded text files work, and file links become `@file` mentions.
- MCP servers that the editor passes when it opens a session. throng still uses the repository's `.mcp.json` and `.throng/mcp.json`.
- Reloading an earlier thread (`session/load`). Use `throng --resume` in a terminal.

## Troubleshooting

- `throng doctor` says what is installed, which model throng will use, and how to fix each gap.
- In Zed, `dev: open acp logs` shows every message between Zed and throng.
- throng writes its own logs to stderr. Its stdout carries only ACP messages.

## The registry entry

The entry lives in `packaging/acp/throng/`: `agent.json` and the 16x16 `icon.svg`. To check it with the registry's own validator, pinned to a commit:

```
pip install jsonschema
python3 packaging/acp/validate.py                        # schema, version pinning, icon
python3 packaging/acp/validate.py --auth-check <throng>  # the registry's initialize and auth check
python3 packaging/acp/validate.py --release              # after the release: URLs, version, checksums
python3 packaging/acp/validate.py --release --write-sha256
```

CI runs the first two on every push.
