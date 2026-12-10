// The compact layout for the VS Code sidebar: the composer on top, then a small
// Swarm Field, the counts, the result with Show diff / Apply / Discard, and a
// condensed stream. The full panel is one click away.

import { Composer } from "./composer";
import { Field } from "./field";
import { esc, fmtClock, fmtInt, fmtUsd, plural } from "./fmt";
import { MODES } from "./modes";
import { store } from "./store";
import { theme } from "./theme";
import { host, transport } from "./transport";
import { diffStat, ICONS } from "./views/common";
import { bindField } from "./views/fieldview";
import { StreamList } from "./views/stream";
import { verdict } from "./views/changes";

export function mountCompact(root: HTMLElement) {
  root.innerHTML = `<div class="cshell" id="cshell">
    <header class="ctop"><span class="mark"></span><span class="word">throng</span>${transport.kind === "demo" ? `<span class="demo-badge">demo</span>` : ""}<span class="pill" id="cstatus">idle</span><span class="grow"></span>
      <button class="ghost icon" id="cstop" title="Stop the swarm" hidden>${ICONS.stop}</button><button class="ghost icon" id="copen" title="Open the swarm panel">${ICONS.expand}</button></header>
    <div class="cinstall" id="cinstall" hidden></div>
    <div id="ccomp"></div>
    <div class="cidle" id="cidle">${MODES.map((m) => `<div class="tip"><b>${m.label}</b><span>${esc(m.hint)}</span></div>`).join("")}<p class="dim">Agents work on copies. Your files change only when you apply a verified change.</p></div>
    <div class="crun" id="crun" hidden>
      <div class="cgoal" id="cgoal"></div>
      <div class="cfield"><canvas class="fc"></canvas><canvas class="fu"></canvas></div>
      <div class="ccounts" id="ccounts"></div>
      <div class="cres" id="cres"></div>
      <div class="ccap">Activity</div>
      <div class="cstream scroll" id="cstream"></div>
    </div>
  </div><div class="toast" id="toast" hidden></div>`;

  const composer = new Composer(true);
  document.getElementById("ccomp")!.appendChild(composer.el);
  const toastEl = document.getElementById("toast")!;
  let tt = 0;
  const toast = (msg: string, bad = false) => {
    toastEl.textContent = msg;
    toastEl.className = `toast${bad ? " bad" : ""}`;
    toastEl.hidden = false;
    clearTimeout(tt);
    tt = window.setTimeout(() => (toastEl.hidden = true), 5000);
  };
  composer.onError = (m) => {
    if (/not installed|install throng/i.test(m)) showInstall(m);
  };
  host.onMessage((m) => {
    if (m.action === "toast") toast(m.text, m.bad);
  });

  const field = new Field(root.querySelector(".cfield .fc")!, root.querySelector(".cfield .fu")!);
  field.compact = true;
  bindField(field);
  const list = new StreamList(document.getElementById("cstream")!, { compact: true, max: 120 });
  document.getElementById("copen")!.onclick = () => {
    if (!host.openPanel()) location.search = location.search.replace(/mode=compact&?/, "");
  };
  document.getElementById("cstop")!.onclick = () => void transport.call("stop", { id: store.run?.id ?? null }).then(() => toast("Stopping. Verified work is kept."));
  let dismissed: string | null = null;

  const paint = () => {
    const run = store.run;
    const st = run?.status ?? "idle";
    const pill = document.getElementById("cstatus")!;
    pill.textContent = st;
    pill.className = `pill ${st.split(":")[0].replace(/\s+/g, "-")}`;
    document.getElementById("cstop")!.hidden = !store.running;
    document.getElementById("cidle")!.hidden = !!run;
    document.getElementById("crun")!.hidden = !run;
    if (!run) return;
    document.getElementById("cgoal")!.textContent = run.goal.split("\n")[0];
    const c = store.counts();
    const sp = store.spend();
    document.getElementById("ccounts")!.innerHTML = `<span><b class="live">${c.alive}</b> working</span><span><b class="ok">${c.verified}</b> verified</span><span><b class="bad">${c.failed}</b> failed</span><span class="dim">${fmtClock((run.t1 ?? store.clock()) - run.t0)}</span><span class="dim">${sp.usd > 0 ? fmtUsd(sp.usd) : `${fmtInt(sp.tokens)} tok`}</span>`;
    const r = store.result;
    const box = document.getElementById("cres")!;
    if (r && !store.running && dismissed !== r.id) {
      const ds = store.patchText ? diffStat(store.patchText) : null;
      const can = !!r.verified?.ok && !!ds && !r.applied;
      box.innerHTML = `${verdict(r.verified, r)}${ds ? `<div class="dstat">${plural(ds.files, "file")} <i class="add">+${ds.add}</i> <i class="del">−${ds.del}</i></div>` : ""}<div class="btns">${ds ? `<button class="ghost" data-a="diff">Show diff</button>` : ""}${can ? `<button class="primary" data-a="apply">Apply</button>` : r.applied ? `<span class="applied">${ICONS.check} Applied</span>` : ""}<button class="ghost" data-a="discard">${r.applied ? "Close" : "Discard"}</button></div>`;
      box.querySelectorAll<HTMLButtonElement>("[data-a]").forEach(
        (b) =>
          (b.onclick = async () => {
            const a = b.dataset.a;
            if (a === "diff") {
              if (!host.openDiff(r.id)) host.openPanel("changes");
            } else if (a === "apply") {
              b.disabled = true;
              try {
                const files = await host.apply(r.id);
                store.markApplied();
                toast(`Applied to ${plural(files.length, "file")}.`);
              } catch (e) {
                toast(e instanceof Error ? e.message : String(e), true);
                b.disabled = false;
              }
            } else if (a === "discard") {
              dismissed = r.id;
              if (host.kind === "vscode") void transport.call("host:discard", { id: r.id });
              paint();
            }
          }),
      );
    } else box.innerHTML = "";
  };
  store.on(["run", "agents", "result", "metrics"], paint);
  store.on(["stream", "run"], () => list.render());
  theme.onChange(() => list.render());
  window.setInterval(paint, 1000);

  function showInstall(msg: string) {
    const box = document.getElementById("cinstall")!;
    const cmd = (msg.match(/`([^`]+)`/) ?? [])[1] ?? "";
    box.hidden = false;
    box.innerHTML = `<div class="ik">throng is not installed</div><p>The extension runs the throng binary on this machine. Install it with one command:</p>${cmd ? `<pre class="cmd">${esc(cmd)}</pre>` : ""}
      <div class="btns"><button class="primary" data-i="install">Install in a terminal</button><button class="ghost" data-i="copy">Copy</button><button class="ghost" data-i="locate">Locate binary…</button><button class="ghost" data-i="demo">Watch the demo</button></div>`;
    box.querySelectorAll<HTMLButtonElement>("[data-i]").forEach(
      (b) =>
        (b.onclick = () => {
          const a = b.dataset.i!;
          if (a === "copy") {
            host.copy(cmd);
            b.textContent = "Copied";
          } else void transport.call(`host:${a}`, {});
        }),
    );
  }

  store.start();
  void store
    .boot()
    .then(() => {
      composer.refreshChip();
      document.getElementById("cinstall")!.hidden = true;
    })
    .catch((e) => {
      const msg = e instanceof Error ? e.message : String(e);
      if (/not installed|install throng/i.test(msg)) showInstall(msg);
      else toast(`Could not reach throng: ${msg}`, true);
    });
  paint();
  (window as unknown as { throng: unknown }).throng = { store, composer, theme };
}
