// The extension in a real VS Code (downloaded by @vscode/test-electron), for CI
// on Linux under xvfb. Never run this on a desktop: it opens a VS Code window.
//
//   THRONG_EXE=<throng binary> xvfb-run -a node test/electron/run.mjs
//
// The workspace is a tiny crate whose .throng/config.toml makes the chat's lead
// `mock-ci/test`; THRONG_TEST_SCRIPT has `throng serve` register that scripted
// provider (crates/harness/src/session/mock.rs), so a chat turn round-trips
// with no model and no network.

import { runTests } from "@vscode/test-electron";
import { existsSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

if (!process.env.CI && !process.argv.includes("--yes-open-a-window")) {
  console.error("This test opens a VS Code window. It runs in CI (xvfb). Pass --yes-open-a-window to run it anyway.");
  process.exit(2);
}
const here = resolve(import.meta.dirname);
const ext = resolve(here, "..", "..");
const exe = resolve(process.env.THRONG_EXE ?? "");
if (!process.env.THRONG_EXE || !existsSync(exe)) throw new Error(`THRONG_EXE must point at a throng binary (got '${process.env.THRONG_EXE ?? ""}')`);
if (!existsSync(join(ext, "dist", "extension.js")) || !existsSync(join(ext, "webview", "index.html"))) throw new Error("build first: npm run build in ui/, then node esbuild.mjs here");

const root = mkdtempSync(join(tmpdir(), "throng-vsc-test-"));
const ws = join(root, "demo");
const files = {
  "Cargo.toml": '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n',
  "src/lib.rs": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn adds() {\n        assert_eq!(super::add(2, 2), 4);\n    }\n}\n",
  ".throng/config.toml": '[models]\nlead = "mock-ci/test"\nworker = "mock-ci/test"\n',
  ".vscode/settings.json": JSON.stringify({ "throng.path": exe, "throng.dataDir": join(root, "data") }, null, 2),
};
for (const [p, c] of Object.entries(files)) {
  mkdirSync(dirname(join(ws, p)), { recursive: true });
  writeFileSync(join(ws, p), c);
}

try {
  await runTests({
    version: process.env.VSCODE_VERSION || "stable",
    extensionDevelopmentPath: ext,
    extensionTestsPath: join(here, "suite.cjs"),
    launchArgs: [ws, "--disable-extensions", "--disable-workspace-trust", "--skip-welcome", "--skip-release-notes", "--disable-gpu", "--no-sandbox"],
    extensionTestsEnv: { THRONG_TEST_SCRIPT: join(here, "script.json"), THRONG_TEST_WORKSPACE: ws, RUST_LOG: "warn" },
  });
  console.log("editor test passed");
} catch (e) {
  console.error(`editor test failed: ${e}`);
  process.exit(1);
}
