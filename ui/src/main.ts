import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource/instrument-serif/400-italic.css";
import "./style.css";
import "./chat.css";

import { mountApp } from "./app";
import { mountChat } from "./chat";
import { mountCompact } from "./compact";
import { theme } from "./theme";
import { diag, host } from "./transport";

theme.init();
const root = document.querySelector<HTMLElement>("#app")!;
document.documentElement.classList.toggle("compact", host.compact);
document.documentElement.classList.toggle("in-vscode", host.kind === "vscode" || theme.vscode);
// The compact layout is the chat (VS Code sidebar). `layout=swarm` keeps the older
// swarm-first sidebar (goal box, small field, result) for anyone who wants it.
if (host.compact && new URLSearchParams(location.search).get("layout") === "swarm") mountCompact(root);
else if (host.compact) mountChat(root);
else mountApp(root);
diag("boot", host.compact ? "chat" : "full");
