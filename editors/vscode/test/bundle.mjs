// Bundle the vscode-free parts of the extension (server, client, html) plus the
// shared modes into one CommonJS module the Node tests can load.
import { build } from "esbuild";
import { createRequire } from "node:module";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export async function load() {
  const here = join(import.meta.dirname, "..");
  const out = join(mkdtempSync(join(tmpdir(), "throng-ext-")), "parts.cjs");
  await build({
    stdin: {
      contents: `export * from "./src/html"; export * from "./src/server"; export * from "./src/client"; export * from "./src/verdict"; export { startArgs } from "../../ui/src/modes"; export { parsePatch, applyFile } from "../../ui/src/patch";`,
      resolveDir: here,
      loader: "ts",
    },
    bundle: true,
    platform: "node",
    format: "cjs",
    target: "node20",
    outfile: out,
    external: ["bufferutil", "utf-8-validate"],
    logLevel: "silent",
  });
  return createRequire(import.meta.url)(out);
}
