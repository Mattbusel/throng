# throng for VS Code

Run a swarm of coding agents on your repo. You only see a change after your real tests pass it.

![16 agents fixing four bugs in the throng panel](https://raw.githubusercontent.com/Mattbusel/throng/main/docs/shots/vscode/swarm.gif)

- Type a goal, pick Fix, Build or Review, press Enter.
- Watch every agent live: reasoning, tool calls, test results, cost.
- Review the verified change in VS Code's diff editor. Apply or discard.
- Bring your own key (Anthropic, OpenAI, OpenRouter, Gemini) or run local models (Ollama, LM Studio). No markup on tokens.
- Share one build engine across agents. In the demo run, 16 agents asked for 101 test runs and 72 were answered from cache.

## Install

1. Install this extension.
2. Install throng: `cargo install throng`, or click Install in the throng view.
3. Open the throng view in the Activity Bar.

No binary yet? Run **throng: Watch a demo swarm**. It replays a recorded run.

## Example

Open a repo with failing tests. Type `make the failing tests pass`, keep **Fix**, press Enter. The agents try in parallel. When a change passes your tests, throng offers it as a diff to apply or discard.

![Diff review with the engine's verdict](https://raw.githubusercontent.com/Mattbusel/throng/main/docs/shots/vscode/panel-changes-dark.png)

## Links

- Source and issues: https://github.com/Mattbusel/throng
- Settings: `throng.provider`, `throng.model`, `throng.baseUrl`, `throng.agents`, `throng.budgetUsd`, `throng.path`
- Cursor, Windsurf and VSCodium: install from Open VSX.
