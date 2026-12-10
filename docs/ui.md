# UI and VS Code extension

One UI build (`ui/dist`) runs in four places: the desktop app (Tauri IPC), a browser tab on `throng serve` (HTTP + WebSocket), the VS Code panel and sidebar (postMessage through the extension), and demo mode (a recorded swarm or chat replayed in the page).

Chat first: the desktop app and a browser tab open on the chat, the VS Code sidebar is the chat, and the VS Code panel opens on the swarm views.

## Views

| Key | View | Shows |
| --- | --- | --- |
| 1 | Chat | the conversation with the lead: answers, tool rows, change sets with the engine's verdict, plan, questions, swarms it started |
| 2 | Field | every agent on a sunflower spiral around the engine; checks fly in, cache hits fly out |
| 3 | Stream | each agent's reasoning, tool calls and check results as they stream |
| 4 | Graph | goal, rounds, planners, work items, agents, merges, result; click an agent to inspect it |
| 5 | Changes | the verified change per file, split or unified, with the engine's verdict and Apply |
| 6 | Timeline | one lane per agent: model time, tool ticks by kind, check bars |
| 7 | Resources | CPU lanes, memory, cache hit rate, builds and compute saved |
| 8 | Cost | spend against the budget, burn rate, by model, by agent |
| 9 | Agents | success rate, steps, time to first green check, tokens per verified change |
| 0 | Knowledge | lessons with measured effect, fragile files, tool requests |

`Ctrl+K` opens the command bar. `N` focuses the goal input, `F` follows the busiest agent, `J`/`K` step through agents, `I` toggles the inspector, `T` switches light and dark, `?` lists every key.

## Chat

- Driven by `session.*` calls and `{"t":"session"}` events (table in `crates/app/src/session_api.rs`).
- Keys in the composer: Enter sends, Shift+Enter breaks a line, Shift+Tab cycles ask, verified and plan, `@` completes a file (`session.files`), `/` lists commands, Esc interrupts the lead.
- Commands: `/new`, `/resume`, `/mode`, `/plan`, `/apply`, `/discard`, `/undo`, `/diff`, `/verify`, `/swarm <goal>`, `/compact [focus]`, `/clear`, `/model <provider/model>`, `/budget <usd>`, `/views`, `/help`.
- Each turn's edits show on their tool rows as they happen and as one change set when the turn ends: the cumulative unapplied diff, the final check, Apply and Discard. In VS Code, Review opens the native diff editor.
- A swarm the lead starts feeds the same store as any swarm, so Field, Graph, Timeline and Changes show it; the chat card holds a live field.
- `?mode=compact` is the chat alone (the VS Code sidebar). `?mode=compact&layout=swarm` is the older swarm-first sidebar.

## Code map

- `ui/src/store.ts`: the one model of the swarm, built from the event stream.
- `ui/src/session.ts`: the one model of the chat; `ui/src/chat.ts` renders it; `ui/src/md.ts` is the markdown and code highlighter.
- `ui/src/demo-session.ts`: replays `ui/public/demo/session.json.gz` (`?demo=session`, and the demo in the compact layout).
- `ui/src/transport.ts`: Tauri, bridge, VS Code and demo transports, and `host` (what the shell can do: native diff, folder picker, settings).
- `ui/src/demo.ts`: replays `ui/public/demo/recording.json.gz` on a virtual clock.
- `ui/src/modes.ts`: Fix / Build / Review to `start` arguments. The extension bundles the same file.
- `ui/src/patch.ts`: unified diff parsing and application. The extension bundles it for the native diff.
- `editors/vscode/src/extension.ts`: one `throng serve --port 0 --exit-with-stdin` per window, the relay, commands, status bar, native diff, keys in SecretStorage.

## Run it

- Browser: `throng serve --port 7899 --token dev`, then `npm run dev` in `ui/` and open `http://localhost:5173/?token=dev`.
- Demo: open `ui/dist/index.html?demo` through any static server, or run **throng: Watch a demo swarm** in VS Code.
- Record a new demo: `node ui/e2e/record.mjs --exe <throng> --pattern fanout --agents 16 --model qwen3.5:9b`.
- Record the chat demo: `node ui/e2e/record-session.mjs --exe <throng> --model ollama/qwen3.5:9b` with a local model, or `--script ui/e2e/session-script.json` for scripted model replies over a local OpenAI-compatible endpoint (the session, tools, diffs, checks and swarm stay real). Paths are rewritten to `~/code/tally`.

## Check it (headless)

- `npm run build && npm run lint` in `ui/` and `editors/vscode/`.
- `node ui/e2e/shots.mjs`: every view from the demo, dark and light, to `docs/shots/ui/`.
- `node ui/e2e/chat-shots.mjs`: the chat demo, sidebar and full layout, dark and light, to `docs/shots/chat/`. `node ui/e2e/chat-gif.mjs <frames>` then `python ui/e2e/gif.py <frames> docs/shots/chat/chat.gif 960 11` makes the GIF.
- CI job `vscode` (`.github/workflows/ci.yml`): builds the Linux CLI, runs `editors/vscode/test/electron/run.mjs` under xvfb with `@vscode/test-electron`: activation, every command registered, both webviews boot with no CSP violation or page error (the UI reports them as `diag` messages, read through the internal `throng._diag` command), and a chat turn against the scripted provider (`THRONG_TEST_SCRIPT`). It opens a VS Code window, so it refuses to run outside CI.
- `node editors/vscode/test/server.test.mjs` with `THRONG_EXE` set: finds the binary, starts `serve --port 0`, calls the API, reads the WebSocket, stops it.
- `node editors/vscode/test/webview.mjs`: the webviews exactly as VS Code builds them (CSP, nonce, theme variables, relay) to `docs/shots/vscode/`. Add `--live <throng> --no-model` to relay to a real server, or `--live <throng>` to run a real swarm from the sidebar.
- `node ui/e2e/run.mjs --exe <throng>`: a real swarm through the browser UI.
- `npx vsce package --no-dependencies` in `editors/vscode/` builds the `.vsix`.

## Release notes for the extension

- Bundled binary: put `throng` (`throng.exe` on Windows) in `editors/vscode/bin/<platform>-<arch>/`, for example `bin/win32-x64/`, `bin/linux-x64/`, `bin/darwin-arm64/`, then run `npx vsce package --target <platform>-<arch>`. The extension uses it after `throng.path` and before `PATH`.
- The release workflow does this for win32-x64, win32-arm64, linux-x64, linux-arm64 (static musl), darwin-x64 and darwin-arm64, plus a universal VSIX without a binary, on every `v*` tag and on the manual dry run. The VSIX files are workflow artifacts (`throng-vsix-<target>`) and release assets with sha256 files. Publishing to the Marketplace and Open VSX stays manual.
- Install commands shown when no binary is found live in `editors/vscode/src/server.ts` (`INSTALL`).
- Provider kinds sent to `start`: `anthropic`, `openai`, `ollama`; `openrouter`, `gemini` and `lmstudio` are tried natively first and fall back to `openai` with their OpenAI-compatible base URL. Keys reach throng as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY` (and `GOOGLE_API_KEY`).
