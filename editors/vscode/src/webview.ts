// Load the shared UI build (copied from ui/dist into webview/) into a webview.
// The UI talks to throng through postMessage, never over the wire.

import { randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import * as vscode from "vscode";
import { buildHtml } from "./html";

export interface Boot {
  mode: "full" | "compact";
  demo?: boolean;
  /** With demo: replay the recorded chat. */
  demoSession?: boolean;
  defaults?: Record<string, unknown>;
}

export function webviewOptions(extensionUri: vscode.Uri): vscode.WebviewOptions {
  return { enableScripts: true, localResourceRoots: [vscode.Uri.joinPath(extensionUri, "webview")] };
}

export function html(webview: vscode.Webview, extensionUri: vscode.Uri, boot: Boot): string {
  const root = vscode.Uri.joinPath(extensionUri, "webview");
  const base = webview.asWebviewUri(root).toString();
  const index = readFileSync(vscode.Uri.joinPath(root, "index.html").fsPath, "utf8");
  return buildHtml(index, base, webview.cspSource, randomBytes(16).toString("base64"), {
    host: "vscode",
    mode: boot.mode,
    demo: !!boot.demo,
    demoUrl: `${base}/demo/recording.json.gz`,
    demoSession: !!boot.demoSession,
    demoSessionUrl: `${base}/demo/session.json.gz`,
    defaults: boot.defaults ?? {},
  });
}
