// throng for VS Code (and Cursor, Windsurf, VSCodium via Open VSX).
//
// One `throng serve` per window, started on first use with a random token and
// a free port. The sidebar (compact) and the panel (full) load the shared UI
// build and talk to it through postMessage; the extension relays commands and
// the event stream. API keys live in SecretStorage and reach throng only
// through its environment. Proposed changes open in the native diff editor.

import { existsSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { basename, isAbsolute, join } from "node:path";
import * as vscode from "vscode";
import { applyFile, parsePatch, type FileDiff } from "../../../ui/src/patch";
import { startArgs, type ModeRequest } from "../../../ui/src/modes";
import { ThrongClient } from "./client";
import { findThrong, INSTALL, installCommand, ThrongServer } from "./server";
import { html, webviewOptions } from "./webview";

interface ProviderDef {
  /** Kind every throng build understands. */
  kind: string;
  /** A native kind newer builds may have; tried first, falls back to `kind`. */
  native?: string;
  base?: string;
  /** Env vars the key is exported as when this provider is active. */
  env: string[];
  keyless?: boolean;
  label: string;
}

const PROVIDERS: Record<string, ProviderDef> = {
  anthropic: { kind: "anthropic", env: ["ANTHROPIC_API_KEY"], label: "Anthropic" },
  openai: { kind: "openai", env: ["OPENAI_API_KEY"], label: "OpenAI" },
  openrouter: { kind: "openai", native: "openrouter", base: "https://openrouter.ai/api/v1", env: ["OPENROUTER_API_KEY", "OPENAI_API_KEY"], label: "OpenRouter" },
  gemini: { kind: "openai", native: "gemini", base: "https://generativelanguage.googleapis.com/v1beta/openai", env: ["GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENAI_API_KEY"], label: "Gemini" },
  ollama: { kind: "ollama", env: [], keyless: true, label: "Ollama" },
  lmstudio: { kind: "openai", native: "lmstudio", base: "http://127.0.0.1:1234/v1", env: ["OPENAI_API_KEY"], keyless: true, label: "LM Studio" },
  "openai-compatible": { kind: "openai", env: ["OPENAI_API_KEY"], label: "OpenAI-compatible" },
};

interface SwarmStatus {
  id: string;
  status: string;
  alive: number;
  verified: number;
  failed: number;
  total: number;
  cost: number;
  tokens: number;
}

interface CheckBrief {
  profile: string;
  ok: boolean;
  wait_ms: number;
  units: { unit: string; ok: boolean; passed: number; failed: number; cached: boolean; failing: string[]; output_tail: string }[];
}

interface Snapshot {
  swarm: { id: string; status: string; goal: string };
  result: { id: string; status: string; verified: { ok: boolean } | null; applied: boolean; summary: string; verified_agents: number; agents: number } | null;
  patch_text: string | null;
  spec?: { repo: string };
}

class NotInstalled extends Error {}

let ctx: vscode.ExtensionContext;
let log: vscode.OutputChannel;
let server: ThrongServer | null = null;
let client: ThrongClient | null = null;
let starting: Promise<ThrongClient> | null = null;
let envSig = "";
let swarm: SwarmStatus | null = null;
let bar: vscode.StatusBarItem;
let panel: vscode.WebviewPanel | null = null;
let demoPanel: vscode.WebviewPanel | null = null;
const webviews = new Set<vscode.Webview>();
const ready = new Set<vscode.Webview>();
const overrides: { agents?: number; budget_usd?: number } = {};
let proposal: { id: string; repo: string; files: FileDiff[]; verified: boolean } | null = null;
const proposed = new Map<string, string>();
const proposedChanged = new vscode.EventEmitter<vscode.Uri>();
let warnedInstall = false;

const cfg = () => vscode.workspace.getConfiguration("throng");

function repoFolder(): string | undefined {
  const active = vscode.window.activeTextEditor?.document.uri;
  const f = (active && vscode.workspace.getWorkspaceFolder(active)) ?? vscode.workspace.workspaceFolders?.[0];
  return f?.uri.scheme === "file" ? f.uri.fsPath : undefined;
}

function defaults() {
  const c = cfg();
  const repo = repoFolder();
  return {
    repo,
    workspaceName: repo ? basename(repo) : undefined,
    provider: c.get<string>("provider") || "ollama",
    model: c.get<string>("model") || undefined,
    agents: overrides.agents ?? c.get<number>("agents") ?? 8,
    budget_usd: overrides.budget_usd ?? c.get<number | null>("budgetUsd") ?? undefined,
  };
}

function broadcast(msg: unknown) {
  for (const w of ready) void w.postMessage(msg);
}

function pushDefaults() {
  broadcast({ type: "host", action: "defaults", defaults: defaults() });
}

// ---------- the server ----------

async function serverEnv(): Promise<NodeJS.ProcessEnv> {
  const env: NodeJS.ProcessEnv = { ...process.env };
  const active = cfg().get<string>("provider") || "ollama";
  for (const [name, p] of Object.entries(PROVIDERS)) {
    const key = await ctx.secrets.get(`throng.key.${name}`);
    if (!key || !p.env.length) continue;
    // Every stored key under its own name; the shared OPENAI_API_KEY slot only for the active provider.
    for (const v of p.env) if (v !== "OPENAI_API_KEY" || name === active || name === "openai") env[v] = key;
  }
  const ap = PROVIDERS[active];
  const activeKey = await ctx.secrets.get(`throng.key.${active}`);
  if (ap && activeKey) for (const v of ap.env) env[v] = activeKey;
  if (active === "lmstudio" && !env.OPENAI_API_KEY) env.OPENAI_API_KEY = "lm-studio";
  env.THRONG_CLIENT = "vscode";
  return env;
}

function signature(env: NodeJS.ProcessEnv): string {
  const keys = Object.values(PROVIDERS).flatMap((p) => p.env);
  return JSON.stringify([cfg().get("path"), cfg().get("dataDir"), ...keys.map((k) => env[k] ?? "")]);
}

async function ensureClient(): Promise<ThrongClient> {
  if (client && server?.running) return client;
  if (starting) return starting;
  starting = (async () => {
    const found = findThrong(cfg().get<string>("path"), ctx.extensionPath);
    if (!found) {
      const p = cfg().get<string>("path");
      throw new NotInstalled(p ? `throng was not found at ${p}. Fix throng.path, or install it with \`${installCommand()}\`.` : `throng is not installed. Install it with \`${installCommand()}\` (or \`${INSTALL.cargo}\`), or set throng.path.`);
    }
    const env = await serverEnv();
    envSig = signature(env);
    const dataDir = cfg().get<string>("dataDir") || undefined;
    const s = new ThrongServer({ exe: found.path, cwd: repoFolder() ?? homedir(), env, dataDir, log: (l) => log.appendLine(l) });
    log.appendLine(`starting ${found.path} (${found.source})`);
    const info = await s.start();
    log.appendLine(`throng ${info.version || "(version unknown)"} listening on 127.0.0.1:${info.port}`);
    server = s;
    s.onExit = (code) => {
      log.appendLine(`throng serve exited (${code})`);
      if (server === s) {
        server = null;
        client?.close();
        client = null;
        setStatus();
      }
    };
    const c = new ThrongClient(s.base, s.token);
    c.onPush = onPush;
    c.onState = (up) => log.appendLine(up ? "event stream connected" : "event stream closed");
    c.connect();
    client = c;
    return c;
  })();
  try {
    return await starting;
  } catch (e) {
    if (e instanceof NotInstalled && !warnedInstall) {
      warnedInstall = true;
      void vscode.window.showWarningMessage(e.message.replace(/`/g, ""), "Install", "Locate binary", "Watch demo").then((pick) => {
        if (pick === "Install") void runInstall();
        else if (pick === "Locate binary") void locateBinary();
        else if (pick === "Watch demo") openPanel(undefined, true);
      });
    }
    throw e;
  } finally {
    starting = null;
  }
}

async function restartServer(reason: string) {
  if (swarm && (swarm.status === "running" || swarm.status === "preparing")) {
    void vscode.window.showInformationMessage(`throng: ${reason}. It takes effect after the running swarm finishes.`);
    return;
  }
  client?.close();
  server?.stop();
  client = null;
  server = null;
  log.appendLine(`restarting: ${reason}`);
  try {
    await ensureClient();
    broadcast({ type: "host", action: "toast", text: `throng restarted: ${reason}.` });
  } catch (e) {
    log.appendLine(String(e));
  }
}

// ---------- event stream ----------

function onPush(raw: string) {
  let p: { t: string; swarm?: unknown; events?: { type: string; status?: string; summary?: string; swarm?: string }[] };
  try {
    p = JSON.parse(raw);
  } catch {
    return;
  }
  broadcast({ type: "push", data: p });
  if (p.t === "metrics" && p.swarm) {
    const s = p.swarm as SwarmStatus;
    swarm = { id: s.id, status: s.status, alive: s.alive, verified: s.verified, failed: s.failed, total: s.total, cost: s.cost, tokens: s.tokens };
    setStatus();
  } else if (p.t === "batch" && p.events) {
    for (const e of p.events) {
      if (e.type === "swarm_started" && e.swarm) {
        swarm = { id: e.swarm, status: "running", alive: 0, verified: 0, failed: 0, total: 0, cost: 0, tokens: 0 };
        setStatus();
      } else if (e.type === "swarm_done") void finished(e.swarm ?? "", e.status ?? "", e.summary ?? "");
    }
  }
}

async function finished(id: string, status: string, summary: string) {
  if (swarm) swarm.status = status;
  setStatus();
  const first = summary.split("\n")[0].slice(0, 180);
  if (status === "verified") {
    const pick = await vscode.window.showInformationMessage(`throng: verified change ready. ${first}`, "Show diff", "Apply", "Open panel");
    if (pick === "Show diff") await showDiff(id);
    else if (pick === "Apply") await applyChange(id);
    else if (pick === "Open panel") openPanel("changes");
  } else if (status && !status.startsWith("stopped")) {
    const pick = await vscode.window.showWarningMessage(`throng: ${status}. ${first}`, "Open panel");
    if (pick) openPanel();
  }
}

function setStatus() {
  const s = swarm;
  const live = !!s && (s.status === "running" || s.status === "preparing");
  void vscode.commands.executeCommand("setContext", "throng.running", live);
  if (!s) {
    bar.text = "$(circle-large-outline) throng";
    bar.tooltip = server?.running ? `throng ${server.version} is ready. Click to open the swarm panel.` : "throng: click to open the swarm panel";
  } else if (live) {
    bar.text = `$(loading~spin) throng ${s.alive} working · ${s.verified} ✓${s.failed ? ` · ${s.failed} ✗` : ""}${s.cost > 0 ? ` · $${s.cost.toFixed(2)}` : ""}`;
    bar.tooltip = `Swarm ${s.id}: ${s.total} agents, ${s.alive} working, ${s.verified} verified, ${s.failed} failed. ${s.cost > 0 ? `$${s.cost.toFixed(3)} spent, ` : ""}${s.tokens} tokens.`;
  } else {
    bar.text = s.status === "verified" ? "$(pass-filled) throng: verified change" : `$(circle-large-outline) throng: ${s.status}`;
    bar.tooltip = "Click to open the swarm panel";
  }
  bar.show();
}

// ---------- webviews ----------

function wire(webview: vscode.Webview, mode: "full" | "compact", demo = false) {
  webview.options = webviewOptions(ctx.extensionUri);
  webview.html = html(webview, ctx.extensionUri, { mode, demo, defaults: defaults() });
  webviews.add(webview);
  return webview.onDidReceiveMessage(async (m: { type: string; id?: number; cmd?: string; args?: unknown }) => {
    if (m.type === "ready") {
      ready.add(webview);
      void webview.postMessage({ type: "host", action: "defaults", defaults: defaults() });
      return;
    }
    if (m.type !== "call" || m.id === undefined || !m.cmd) return;
    try {
      const ok = await handle(m.cmd, m.args);
      void webview.postMessage({ type: "reply", id: m.id, ok: ok ?? null });
    } catch (e) {
      void webview.postMessage({ type: "reply", id: m.id, error: e instanceof Error ? e.message : String(e) });
    }
  });
}

function forget(webview: vscode.Webview) {
  webviews.delete(webview);
  ready.delete(webview);
}

async function handle(cmd: string, args: unknown): Promise<unknown> {
  const a = (args ?? {}) as Record<string, unknown>;
  if (cmd.startsWith("host:")) {
    switch (cmd.slice(5)) {
      case "start":
        return startSwarm(a as unknown as ModeRequest);
      case "apply":
        return applyChange((a.id as string) ?? undefined);
      case "verify":
        return verify();
      case "diff":
        return showDiff((a.id as string) ?? undefined);
      case "panel":
        openPanel(a.view as string | undefined);
        return true;
      case "open":
        return openFile(String(a.path ?? ""), Number(a.line ?? 0));
      case "settings":
        await vscode.commands.executeCommand("workbench.action.openSettings", "@ext:tensorust.throng");
        return true;
      case "overrides":
        if (typeof a.agents === "number") overrides.agents = a.agents;
        overrides.budget_usd = typeof a.budget_usd === "number" ? a.budget_usd : undefined;
        pushDefaults();
        return true;
      case "copy":
        await vscode.env.clipboard.writeText(String(a.text ?? ""));
        return true;
      case "discard":
        await discard();
        return true;
      case "install":
        await runInstall();
        return true;
      case "locate":
        await locateBinary();
        return true;
      case "demo":
        openPanel(undefined, true);
        return true;
      default:
        throw new Error(`unknown host action ${cmd}`);
    }
  }
  const c = await ensureClient();
  return c.call(cmd, args);
}

class Sidebar implements vscode.WebviewViewProvider {
  resolveWebviewView(view: vscode.WebviewView) {
    const sub = wire(view.webview, "compact");
    view.onDidDispose(() => {
      sub.dispose();
      forget(view.webview);
    });
    // Start the server as soon as the sidebar shows, so it is warm by the first goal.
    void ensureClient().catch((e) => log.appendLine(String(e)));
  }
}

function openPanel(view?: string, demo = false) {
  const existing = demo ? demoPanel : panel;
  if (existing) {
    existing.reveal();
    if (view) void existing.webview.postMessage({ type: "host", action: "view", view });
    return;
  }
  const p = vscode.window.createWebviewPanel(demo ? "throng.demo" : "throng.panel", demo ? "throng demo" : "throng", vscode.ViewColumn.Active, { ...webviewOptions(ctx.extensionUri), retainContextWhenHidden: true });
  p.iconPath = vscode.Uri.joinPath(ctx.extensionUri, "media", "icon.png");
  const sub = wire(p.webview, "full", demo);
  if (demo) demoPanel = p;
  else panel = p;
  p.onDidDispose(() => {
    sub.dispose();
    forget(p.webview);
    if (demo) demoPanel = null;
    else panel = null;
  });
  if (view) {
    const once = p.webview.onDidReceiveMessage((m: { type: string }) => {
      if (m.type === "ready") {
        once.dispose();
        setTimeout(() => void p.webview.postMessage({ type: "host", action: "view", view }), 300);
      }
    });
  }
  if (!demo) void ensureClient().catch((e) => log.appendLine(String(e)));
}

// ---------- actions ----------

async function startSwarm(req: ModeRequest, pattern?: { pattern: string; ambition: string }): Promise<{ id: string }> {
  const repo = repoFolder();
  if (!repo) throw new Error("Open a folder first: throng works on the folder's repository.");
  const c = await ensureClient();
  const d = defaults();
  const name = d.provider;
  const p = PROVIDERS[name] ?? PROVIDERS.ollama;
  const baseUrl = cfg().get<string>("baseUrl") || undefined;
  if (name === "openai-compatible" && !baseUrl) throw new Error("Set throng.baseUrl for the OpenAI-compatible provider.");
  if (!p.keyless && name !== "openai-compatible" && !(await ctx.secrets.get(`throng.key.${name}`)) && !process.env[p.env[0]]) {
    const pick = await vscode.window.showWarningMessage(`throng: no ${p.label} API key yet.`, "Set API key");
    if (pick) await setApiKey(name);
    if (!(await ctx.secrets.get(`throng.key.${name}`))) throw new Error(`No ${p.label} API key. Run "throng: Set API key".`);
  }
  if (signature(await serverEnv()) !== envSig) await restartServer("keys or provider changed");
  const args: Record<string, unknown> = { ...startArgs({ ...req, repo }, { ...d, provider: p.native ?? p.kind, model: req.model || d.model }) };
  if (pattern) Object.assign(args, pattern, { rounds: 2, goal: req.goal });
  args.agents = req.agents ?? d.agents;
  if (d.budget_usd) args.budget_usd = d.budget_usd;
  args.base_url = baseUrl ?? (p.native ? undefined : p.base);
  const cl = client ?? c;
  try {
    return await cl.call<{ id: string }>("start", args);
  } catch (e) {
    if (p.native && /unknown provider kind/i.test(String(e))) {
      log.appendLine(`this throng has no native '${p.native}' provider; using its OpenAI-compatible endpoint`);
      return cl.call<{ id: string }>("start", { ...args, provider: p.kind, base_url: baseUrl ?? p.base });
    }
    throw e;
  }
}

async function snapshot(id?: string): Promise<Snapshot | null> {
  const c = await ensureClient();
  return c.call<Snapshot | null>("snapshot", { id: id ?? null });
}

const proposedUri = (id: string, rel: string, empty = false) => vscode.Uri.from({ scheme: "throng-proposed", path: `/${rel.replace(/\\/g, "/")}`, query: `${id}${empty ? "&empty" : ""}` });

async function showDiff(id?: string): Promise<boolean> {
  const snap = await snapshot(id);
  const patch = snap?.patch_text;
  if (!snap || !patch) {
    void vscode.window.showInformationMessage(snap?.result ? "throng: this swarm kept no change." : "throng: no finished change to show yet.");
    return false;
  }
  const repo = snap.spec?.repo ?? repoFolder() ?? "";
  const files = parsePatch(patch);
  const sid = snap.swarm.id;
  proposal = { id: sid, repo, files, verified: !!snap.result?.verified?.ok && !snap.result.applied };
  proposed.clear();
  const rows: [vscode.Uri, vscode.Uri, vscode.Uri][] = [];
  let drift = 0;
  for (const f of files) {
    const disk = join(repo, f.path);
    const exists = existsSync(disk);
    const current = exists ? readFileSync(disk, "utf8") : "";
    let next = applyFile(current, f);
    if (next === null) {
      drift++;
      next = `// throng: ${f.path} changed since the swarm's snapshot, so the change below is shown as a patch.\n${patch}`;
    }
    const right = proposedUri(sid, f.path);
    proposed.set(right.toString(), next);
    const left = exists && f.status !== "added" ? vscode.Uri.file(disk) : proposedUri(sid, f.path, true);
    if (!exists) proposed.set(left.toString(), "");
    rows.push([vscode.Uri.file(disk), left, right]);
    proposedChanged.fire(right);
  }
  void vscode.commands.executeCommand("setContext", "throng.hasProposal", true);
  void vscode.commands.executeCommand("setContext", "throng.canApply", proposal.verified);
  const tag = proposal.verified ? "verified" : snap.result?.applied ? "applied" : "not verified";
  if (rows.length === 1) await vscode.commands.executeCommand("vscode.diff", rows[0][1], rows[0][2], `${basename(files[0].path)} ↔ throng (${tag})`);
  else {
    try {
      await vscode.commands.executeCommand("vscode.changes", `throng: ${files.length} files (${tag})`, rows);
    } catch {
      for (const r of rows) await vscode.commands.executeCommand("vscode.diff", r[1], r[2], `${basename(r[0].fsPath)} ↔ throng (${tag})`, { preview: false });
    }
  }
  if (drift) void vscode.window.showWarningMessage(`throng: ${drift} file(s) changed since the swarm started; apply refuses those until they match.`);
  if (proposal.verified) {
    const pick = await vscode.window.showInformationMessage(`throng: ${files.length} file${files.length === 1 ? "" : "s"}, verified by your tests. Apply to the workspace?`, "Apply", "Discard");
    if (pick === "Apply") await applyChange(sid);
    else if (pick === "Discard") await discard();
  }
  return true;
}

async function closeProposalTabs() {
  const tabs = vscode.window.tabGroups.all.flatMap((g) => g.tabs).filter((t) => {
    const i = t.input as { modified?: vscode.Uri; uri?: vscode.Uri; textDiffs?: { modified: vscode.Uri }[] } | undefined;
    if (!i) return false;
    if (i.modified?.scheme === "throng-proposed" || i.uri?.scheme === "throng-proposed") return true;
    return !!i.textDiffs?.some((d) => d.modified.scheme === "throng-proposed");
  });
  if (tabs.length) await vscode.window.tabGroups.close(tabs);
}

async function discard() {
  await closeProposalTabs();
  proposal = null;
  proposed.clear();
  void vscode.commands.executeCommand("setContext", "throng.hasProposal", false);
  void vscode.commands.executeCommand("setContext", "throng.canApply", false);
}

async function applyChange(id?: string): Promise<string[]> {
  const c = await ensureClient();
  const target = id ?? proposal?.id ?? null;
  const r = await c.call<{ applied: string[] }>("apply", { id: target });
  await closeProposalTabs();
  proposal = null;
  void vscode.commands.executeCommand("setContext", "throng.canApply", false);
  void vscode.commands.executeCommand("setContext", "throng.hasProposal", false);
  const files = r.applied;
  void vscode.window.showInformationMessage(`throng: applied to ${files.length} file${files.length === 1 ? "" : "s"}.`, ...(files.length ? ["Open first file"] : [])).then((pick) => {
    const repo = repoFolder();
    if (pick && repo) void vscode.window.showTextDocument(vscode.Uri.file(isAbsolute(files[0]) ? files[0] : join(repo, files[0])));
  });
  broadcast({ type: "host", action: "toast", text: `Applied to ${files.length} file${files.length === 1 ? "" : "s"}.` });
  return files;
}

async function verify(): Promise<CheckBrief | null> {
  const repo = repoFolder();
  if (!repo) {
    void vscode.window.showWarningMessage("throng: open a folder first.");
    return null;
  }
  const c = await ensureClient();
  const r = await vscode.window.withProgress({ location: vscode.ProgressLocation.Notification, title: "throng: running your tests through the engine" }, () => c.call<CheckBrief>("engine_check", { repo }));
  const passed = r.units.reduce((s, u) => s + u.passed, 0);
  const failed = r.units.reduce((s, u) => s + u.failed, 0);
  const cached = r.units.filter((u) => u.cached).length;
  log.appendLine(`verify ${repo}: ${r.ok ? "PASS" : "FAIL"} ${r.profile}, ${passed} passed, ${failed} failed, ${cached}/${r.units.length} units from cache, ${r.wait_ms} ms`);
  for (const u of r.units) {
    log.appendLine(`  ${u.ok ? "ok  " : "FAIL"} ${u.unit} ${u.passed}/${u.passed + u.failed}${u.cached ? " (cache)" : ""}`);
    if (!u.ok) for (const f of u.failing.slice(0, 20)) log.appendLine(`       ${f}`);
  }
  const msg = `throng: ${r.ok ? "tests pass" : "tests fail"}. ${passed} passed, ${failed} failed, ${cached}/${r.units.length} units from cache.`;
  const pick = await (r.ok ? vscode.window.showInformationMessage(msg, "Details") : vscode.window.showWarningMessage(msg, "Details", "Fix with a swarm"));
  if (pick === "Details") log.show(true);
  else if (pick === "Fix with a swarm") {
    const names = r.units.flatMap((u) => u.failing).slice(0, 12).join(", ");
    await startSwarm({ mode: "fix", goal: `Make the failing tests pass${names ? `: ${names}` : ""}.` });
  }
  return r;
}

async function openFile(rel: string, line: number) {
  const repo = proposal?.repo ?? repoFolder();
  if (!repo || !rel) return false;
  const doc = await vscode.workspace.openTextDocument(vscode.Uri.file(isAbsolute(rel) ? rel : join(repo, rel)));
  const ed = await vscode.window.showTextDocument(doc, { preview: true });
  if (line > 0) {
    const pos = new vscode.Position(line - 1, 0);
    ed.selection = new vscode.Selection(pos, pos);
    ed.revealRange(new vscode.Range(pos, pos), vscode.TextEditorRevealType.InCenter);
  }
  return true;
}

async function setApiKey(provider?: string) {
  const name =
    provider ??
    (
      await vscode.window.showQuickPick(
        Object.entries(PROVIDERS)
          .filter(([, p]) => !p.keyless)
          .map(([k, p]) => ({ label: p.label, description: k === cfg().get("provider") ? "current provider" : "", id: k })),
        { title: "throng: which provider's key?" },
      )
    )?.id;
  if (!name) return;
  const key = await vscode.window.showInputBox({ title: `${PROVIDERS[name].label} API key`, prompt: "Stored in VS Code's secret storage. throng gets it only through its environment.", password: true, ignoreFocusOut: true });
  if (key === undefined) return;
  if (key.trim()) await ctx.secrets.store(`throng.key.${name}`, key.trim());
  else await ctx.secrets.delete(`throng.key.${name}`);
  void vscode.window.showInformationMessage(`throng: ${PROVIDERS[name].label} key ${key.trim() ? "saved" : "removed"}.`);
  if (server) await restartServer("API key changed");
}

async function runInstall() {
  const pick = await vscode.window.showQuickPick(
    [
      { label: "Install script", description: installCommand(), cmd: installCommand() },
      { label: "Cargo", description: INSTALL.cargo, cmd: INSTALL.cargo },
    ],
    { title: "Install throng" },
  );
  if (!pick) return;
  const t = vscode.window.createTerminal({ name: "Install throng" });
  t.show();
  t.sendText(pick.cmd, true);
  void vscode.window.showInformationMessage("throng: when the install finishes, run \"throng: Restart the throng server\".", "Restart now").then((p) => {
    if (p) void restartServer("installed");
  });
}

async function locateBinary() {
  const r = await vscode.window.showOpenDialog({ title: "Locate the throng binary", canSelectMany: false, filters: process.platform === "win32" ? { throng: ["exe"] } : undefined });
  if (!r?.[0]) return;
  await cfg().update("path", r[0].fsPath, vscode.ConfigurationTarget.Global);
  await restartServer("binary path set");
}

// ---------- activation ----------

export function activate(context: vscode.ExtensionContext) {
  ctx = context;
  log = vscode.window.createOutputChannel("throng");
  bar = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  bar.command = "throng.openPanel";
  setStatus();
  const reg = (id: string, fn: (...a: never[]) => unknown) =>
    context.subscriptions.push(
      vscode.commands.registerCommand(id, async (...a: never[]) => {
        try {
          return await fn(...a);
        } catch (e) {
          if (!(e instanceof NotInstalled)) void vscode.window.showErrorMessage(`throng: ${e instanceof Error ? e.message : String(e)}`);
        }
      }),
    );
  context.subscriptions.push(
    log,
    bar,
    proposedChanged,
    vscode.window.registerWebviewViewProvider("throng.sidebar", new Sidebar(), { webviewOptions: { retainContextWhenHidden: true } }),
    vscode.workspace.registerTextDocumentContentProvider("throng-proposed", {
      onDidChange: proposedChanged.event,
      provideTextDocumentContent: (uri) => proposed.get(uri.toString()) ?? "",
    }),
    vscode.workspace.onDidChangeConfiguration((e) => {
      if (!e.affectsConfiguration("throng")) return;
      pushDefaults();
      if (server && (e.affectsConfiguration("throng.path") || e.affectsConfiguration("throng.dataDir") || e.affectsConfiguration("throng.provider"))) void restartServer("settings changed");
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(() => pushDefaults()),
    vscode.window.onDidChangeActiveTextEditor(() => pushDefaults()),
  );
  reg("throng.start", async () => {
    const mode = await vscode.window.showQuickPick(
      [
        { label: "$(tools) Fix", description: "agents attack a bug in parallel; the first change your tests pass wins", id: "fix" },
        { label: "$(add) Build", description: "plan a feature, build the parts in parallel, keep what is verified", id: "build" },
        { label: "$(search) Review", description: "find real bugs, prove each with a failing test, fix them", id: "review" },
      ],
      { title: "throng: what kind of swarm?" },
    );
    if (!mode) return;
    const goal = await vscode.window.showInputBox({ title: `throng ${mode.id}`, prompt: mode.id === "build" ? "Describe the feature" : "Describe the goal, or leave empty", ignoreFocusOut: true });
    if (goal === undefined) return;
    const r = await startSwarm({ mode: mode.id as ModeRequest["mode"], goal });
    void vscode.window.setStatusBarMessage(`throng: swarm ${r.id} started`, 4000);
    void vscode.commands.executeCommand("throng.sidebar.focus");
  });
  reg("throng.improve", async () => {
    const r = await startSwarm({ mode: "build", goal: "" }, { pattern: "improve", ambition: "both" });
    void vscode.window.setStatusBarMessage(`throng: making it better (swarm ${r.id})`, 4000);
    void vscode.commands.executeCommand("throng.sidebar.focus");
  });
  reg("throng.verify", () => verify());
  reg("throng.apply", () => applyChange());
  reg("throng.discard", () => discard());
  reg("throng.openPanel", () => openPanel());
  reg("throng.demo", () => openPanel(undefined, true));
  reg("throng.stop", async () => {
    const c = await ensureClient();
    await c.call("stop", { id: swarm?.id ?? null });
    void vscode.window.setStatusBarMessage("throng: stopping. Verified work is kept.", 4000);
  });
  reg("throng.showDiff", () => showDiff());
  reg("throng.setApiKey", () => setApiKey());
  reg("throng.install", () => runInstall());
  reg("throng.restart", () => restartServer("restarted by you"));
  reg("throng.showLog", () => log.show());
}

export function deactivate() {
  client?.close();
  server?.stop();
}
