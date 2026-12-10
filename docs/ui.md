# UI and VS Code extension

One UI build (`ui/dist`) runs in four places: the desktop app (Tauri IPC), a browser tab on `throng serve` (HTTP + WebSocket), the VS Code panel and sidebar (postMessage through the extension), and demo mode (a recorded swarm replayed in the page).

## Views

| Key | View | Shows |
| --- | --- | --- |
| 1 | Field | every agent on a sunflower spiral around the engine; checks fly in, cache hits fly out |
| 2 | Stream | each agent's reasoning, tool calls and check results as they stream |
| 3 | Graph | goal, rounds, planners, work items, agents, merges, result; click an agent to inspect it |
| 4 | Changes | the verified change per file, split or unified, with the engine's verdict and Apply |
| 5 | Timeline | one lane per agent: model time, tool ticks by kind, check bars |
| 6 | Resources | CPU lanes, memory, cache hit rate, builds and compute saved |
| 7 | Cost | spend against the budget, burn rate, by model, by agent |
| 8 | Agents | success rate, steps, time to first green check, tokens per verified change |
| 9 | Knowledge | lessons with measured effect, fragile files, tool requests |

`Ctrl+K` opens the command bar. `N` focuses the goal input, `F` follows the busiest agent, `J`/`K` step through agents, `I` toggles the inspector, `T` switches light and dark, `?` lists every key.

## Code map

- `ui/src/store.ts`: the one model of the swarm, built from the event stream.
- `ui/src/transport.ts`: Tauri, bridge, VS Code and demo transports, and `host` (what the shell can do: native diff, folder picker, settings).
- `ui/src/demo.ts`: replays `ui/public/demo/recording.json.gz` on a virtual clock.
- `ui/src/modes.ts`: Fix / Build / Review to `start` arguments. The extension bundles the same file.
- `ui/src/patch.ts`: unified diff parsing and application. The extension bundles it for the native diff.
- `editors/vscode/src/extension.ts`: one `throng serve --port 0 --exit-with-stdin` per window, the relay, commands, status bar, native diff, keys in SecretStorage.

## Run it

- Browser: `throng serve --port 7899 --token dev`, then `npm run dev` in `ui/` and open `http://localhost:5173/?token=dev`.
- Demo: open `ui/dist/index.html?demo` through any static server, or run **throng: Watch a demo swarm** in VS Code.
- Record a new demo: `node ui/e2e/record.mjs --exe <throng> --pattern fanout --agents 16 --model qwen3.5:9b`.

## Check it (headless)

- `npm run build && npm run lint` in `ui/` and `editors/vscode/`.
- `node ui/e2e/shots.mjs`: every view from the demo, dark and light, to `docs/shots/ui/`.
- `node editors/vscode/test/server.test.mjs` with `THRONG_EXE` set: finds the binary, starts `serve --port 0`, calls the API, reads the WebSocket, stops it.
- `node editors/vscode/test/webview.mjs`: the webviews exactly as VS Code builds them (CSP, nonce, theme variables, relay) to `docs/shots/vscode/`. Add `--live <throng> --no-model` to relay to a real server, or `--live <throng>` to run a real swarm from the sidebar.
- `node ui/e2e/run.mjs --exe <throng>`: a real swarm through the browser UI.
- `npx vsce package --no-dependencies` in `editors/vscode/` builds the `.vsix`.

## Release notes for the extension

- Bundled binary: put `throng` (`throng.exe` on Windows) in `editors/vscode/bin/<platform>-<arch>/`, for example `bin/win32-x64/`, `bin/linux-x64/`, `bin/darwin-arm64/`, then run `npx vsce package --target <platform>-<arch>`. The extension uses it after `throng.path` and before `PATH`.
- Install commands shown when no binary is found live in `editors/vscode/src/server.ts` (`INSTALL`).
- Provider kinds sent to `start`: `anthropic`, `openai`, `ollama`; `openrouter`, `gemini` and `lmstudio` are tried natively first and fall back to `openai` with their OpenAI-compatible base URL. Keys reach throng as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY` (and `GOOGLE_API_KEY`).
