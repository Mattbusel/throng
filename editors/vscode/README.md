# throng for VS Code

**Your agent said done. Did your tests?**

Chat with an AI coding agent, or send the job to a swarm. Only changes that pass your build and tests come back.

**99.995% of DeepMind's AlphaEvolve for $1.12** · **3x fewer false "done"s than Claude Code on Sonnet, at a third of the cost** · **6x faster parallel builds** · MIT. Every run, including the ones we lose: [benchmarks](https://github.com/Mattbusel/throng/blob/main/docs/benchmarks.md).

![The chat: the lead fixes three bugs, the engine verifies them, then a swarm of 3 agents adds a function](https://raw.githubusercontent.com/Mattbusel/throng/main/docs/shots/chat/chat.gif)

- Ask in the sidebar. The lead reads your code, edits a private copy and runs your real tests.
- Review each change with the engine's verdict. Apply or discard. Your files stay untouched until then.
- Press Shift+Tab to pick how edits land: ask, verified (applied once tests pass) or plan (read-only).
- Send big jobs to a swarm. Agents work in parallel on one shared build engine. Only the passing change comes back.
- Use your own key (Anthropic, OpenAI, OpenRouter, Gemini) or a local model (Ollama, LM Studio). No markup on tokens.

## vs the others

| | throng | Claude Code | Codex | Copilot | Cursor | Cline |
| --- | --- | --- | --- | --- | --- | --- |
| Only hands back changes your tests passed | Yes | No | No | No | No | No |
| Parallel agents on one shared build engine | Yes | No | No | No | No | No |
| Any model, local models, no markup | Yes | No | Partly | No | No | Yes |
| Open source | MIT | No | Yes | No | No | Yes |

Sources: [compare.md](https://github.com/Mattbusel/throng/blob/main/docs/compare.md).

## Install

1. Install this extension. The platform builds include the throng binary.
2. Open a folder. Click the throng icon in the Activity Bar.

No model yet? Run **throng: Watch a demo chat**. It replays a recorded chat: the checks, diffs and swarm are real, the model's words are scripted.

## Example

Open a repo with failing tests. Type `The tests fail. Fix the bugs in src/ without touching the tests.` The lead runs the tests, edits, runs them again and shows the diff marked "Verified by your tests". Click Apply.

![The sidebar chat with a verified change set](https://raw.githubusercontent.com/Mattbusel/throng/main/docs/shots/vscode/sidebar-chat-dark.png)

## Links

- Website: https://throng.tensorust.com
- Source and issues: https://github.com/Mattbusel/throng
- Swarm views (Field, Graph, Timeline, Changes): **throng: Open swarm views**
- Settings: `throng.provider`, `throng.model`, `throng.baseUrl`, `throng.agents`, `throng.budgetUsd`, `throng.path`
- Cursor, Windsurf and VSCodium: install from Open VSX.
