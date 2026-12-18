// Bundle the extension into one file and copy the shared UI build (ui/dist)
// into webview/, so the panel and the sidebar load the same UI as the desktop
// app and `throng serve`.
import { build, context } from "esbuild";
import { cpSync, existsSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const here = import.meta.dirname;
const watch = process.argv.includes("--watch");
const production = process.argv.includes("--production");
const ui = resolve(here, "..", "..", "ui", "dist");
const web = join(here, "webview");

if (!existsSync(join(ui, "index.html"))) {
  console.error("ui/dist is missing: run `npm run build` in ui/ first.");
  process.exit(1);
}
rmSync(web, { recursive: true, force: true });
cpSync(ui, web, { recursive: true });
// The favicon is for browser tabs; webviews never load it.
rmSync(join(web, "icon.png"), { force: true });

const opts = {
  entryPoints: [join(here, "src", "extension.ts")],
  bundle: true,
  outfile: join(here, "dist", "extension.js"),
  platform: "node",
  format: "cjs",
  target: "node20",
  external: ["vscode", "bufferutil", "utf-8-validate"],
  sourcemap: !production,
  minify: production,
  logLevel: "info",
};
if (watch) await (await context(opts)).watch();
else await build(opts);

cpSync(join(here, "../../review.mjs"), join(here, "dist/review.mjs"));
cpSync(join(here, "../../plugins/throng-review/skills/verify-pull-request/scripts/inspect.mjs"), join(here, "dist/inspect.mjs"));
