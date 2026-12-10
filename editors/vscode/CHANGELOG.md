# Changelog

## 0.2.0

- Made the sidebar a chat with the lead agent: streamed answers, tool rows that expand, per-edit diffs, and one change set per turn with the engine's verdict, Apply and Discard.
- Added apply modes (ask, verified, plan) on Shift+Tab, the lead's todo list, its questions as buttons, `@file` mentions, slash commands, Esc to interrupt, a context meter and the chat's spend.
- Showed swarms the lead starts inside the chat with a live field; Field, Graph, Timeline and Changes open from the message.
- Opened a chat's unapplied edits in the native diff editor, with Apply and Discard in the editor title.
- Showed the chat's mode, context used and spend in the status bar.
- Added commands: New chat, Resume a chat, Open the chat (Ctrl+Alt+C), Switch apply mode, Interrupt the lead, Watch a demo chat.
- Kept the swarm views in the panel (Open swarm views).
- Shipped one VSIX per platform with the throng binary inside, plus a universal one.
- Added the swarm panel: Swarm Field, live stream, task graph, changes, timeline, resources, cost, agent performance, knowledge.
- Added commands: Start swarm, Make it better, Verify workspace, Apply verified change, Show diff, Stop, Open swarm panel, Set API key, Watch a demo swarm.
- Opened proposed changes in the native diff editor with Apply and Discard.
- Stored API keys in VS Code secret storage; throng gets them only through its environment.
- Showed swarm state, agents working and spend in the status bar.
- Followed the editor's light, dark and high contrast themes.
- Ran `throng serve` per window on a free port with a random token; it exits when VS Code does.
