import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource/instrument-serif/400-italic.css";
import "./style.css";

import { mountApp } from "./app";
import { mountCompact } from "./compact";
import { theme } from "./theme";
import { host } from "./transport";

theme.init();
const root = document.querySelector<HTMLElement>("#app")!;
document.documentElement.classList.toggle("compact", host.compact);
document.documentElement.classList.toggle("in-vscode", host.kind === "vscode" || theme.vscode);
if (host.compact) mountCompact(root);
else mountApp(root);
