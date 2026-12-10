// Runs inside the VS Code extension host (see run.mjs). Plain asserts, no framework.
//
// 1. The extension activates and every contributed command is registered.
// 2. The sidebar (chat) and the panel (swarm views) webviews boot with no CSP
//    violation or page error (the UI reports both through `throng._diag`).
// 3. A chat message typed into the sidebar reaches `throng serve`, the scripted
//    lead reads a file and answers, and the answer comes back to the webview.

const assert = require("node:assert/strict");
const vscode = require("vscode");
const pkg = require("../../package.json");

const wait = (ms) => new Promise((r) => setTimeout(r, ms));

async function until(fn, ms, what) {
  const t0 = Date.now();
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() - t0 > ms) throw new Error(`timed out after ${ms / 1000}s waiting for ${what}`);
    await wait(250);
  }
}

const diag = async () => (await vscode.commands.executeCommand("throng._diag")) ?? [];

async function step(name, fn) {
  const t0 = Date.now();
  try {
    await fn();
    console.log(`ok   ${name} (${Date.now() - t0} ms)`);
  } catch (e) {
    console.log(`FAIL ${name}: ${e && e.message ? e.message : e}`);
    console.log("webview reports:", JSON.stringify(await diag().catch(() => []), null, 1));
    throw e;
  }
}

exports.run = async function run() {
  const id = `${pkg.publisher}.${pkg.name}`;
  await step("activates", async () => {
    const ext = vscode.extensions.getExtension(id);
    assert.ok(ext, `extension ${id} is installed`);
    await ext.activate();
    assert.ok(ext.isActive, "extension is active");
  });

  await step("registers every contributed command", async () => {
    const all = new Set(await vscode.commands.getCommands(true));
    const missing = pkg.contributes.commands.map((c) => c.command).filter((c) => !all.has(c));
    assert.deepEqual(missing, [], "commands missing");
    assert.ok(all.has("throng._diag") && all.has("throng._chatSend"), "internal test commands");
  });

  await step("sidebar chat webview boots", async () => {
    await vscode.commands.executeCommand("throng.sidebar.focus");
    await until(async () => (await diag()).some((d) => d.kind === "boot" && d.text === "chat"), 90_000, "the chat webview to boot");
  });

  await step("panel webview boots", async () => {
    await vscode.commands.executeCommand("throng.openPanel");
    await until(async () => (await diag()).some((d) => d.kind === "boot" && d.text === "full"), 90_000, "the panel webview to boot");
  });

  await step("a chat message round-trips through throng serve", async () => {
    // The sidebar may still be starting the server; the chat sends once it can.
    await vscode.commands.executeCommand("throng.focusChat");
    await wait(1500);
    await vscode.commands.executeCommand("throng._chatSend", "Which crate is this? Read the manifest.");
    const turn = await until(async () => (await diag()).find((d) => d.kind === "turn"), 240_000, "the chat turn to finish");
    const t = JSON.parse(turn.text);
    console.log(`     turn: ${JSON.stringify(t)}`);
    assert.match(t.assistant, /pong/, "the scripted answer reached the webview");
    assert.ok(t.tools >= 1, "the read_file tool row reached the webview");
    assert.equal(t.stopped, null, "the turn finished on its own");
  });

  await step("no CSP violations or page errors", async () => {
    await wait(1000);
    const bad = (await diag()).filter((d) => d.kind === "csp" || d.kind === "error");
    assert.deepEqual(bad, [], "webview problems");
  });
};
