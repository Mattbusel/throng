// node --test scripts/workflow-policy.test.mjs
//
// Rules for .github/workflows that a YAML linter does not check:
// - a job that can mint an OIDC token (id-token: write) installs packages
//   only at exact versions and pipes no download into a shell;
// - `npx --yes` in a job that can write to the repository or mint a token
//   names an exact version;
// - a called workflow gets only the secrets it declares, never `inherit`;
// - every Node test file in the repository (*.test.mjs, .js, .cjs) is run by
//   some workflow.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join, posix, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const dir = join(root, ".github", "workflows");
const workflows = readdirSync(dir)
  .filter((f) => /\.ya?ml$/.test(f))
  .map((f) => ({ file: f, text: readFileSync(join(dir, f), "utf8").replace(/\r\n/g, "\n") }));

/** The workflow-level permissions block, which applies to every job that has none of its own. */
export function workflowPermissions(text) {
  const m = /^permissions:\n((?: {2}.*\n?)*)/m.exec(text + "\n");
  return m ? m[1].replace(/^ {2}/gm, "      ") : "";
}

/** The jobs of a workflow: name, permissions block (its own, else the workflow's) and full text. Two-space YAML, as these files are written. */
export function jobsOf(text) {
  const inherited = workflowPermissions(text);
  const lines = text.split("\n");
  const start = lines.findIndex((l) => l === "jobs:");
  if (start < 0) return [];
  const jobs = [];
  let cur = null;
  for (const l of lines.slice(start + 1)) {
    if (/^\S/.test(l)) break;
    const m = /^ {2}([A-Za-z0-9_-]+):\s*$/.exec(l);
    if (m) jobs.push((cur = { name: m[1], lines: [] }));
    else if (cur) cur.lines.push(l);
  }
  return jobs.map((j) => {
    const body = j.lines.join("\n");
    const perm = /^ {4}permissions:\n((?: {6}.*\n?)*)/m.exec(body + "\n");
    return { name: j.name, body, permissions: perm ? perm[1] : inherited };
  });
}

const writes = (j, scope) => new RegExp(`^ {6}${scope}:\\s*write`, "m").test(j.permissions);

/** Package specs a line installs or runs that are not pinned to an exact version. */
export function unpinned(line) {
  const out = [];
  const args = (rest) => rest.split(/\s+/).filter((a) => a && !a.startsWith("-") && !/^["']?\$/.test(a));
  let m;
  if ((m = /\bnpx\s+((?:-\S+\s+)*)(\S+)/.exec(line)) && !/@\d+\.\d+\.\d+$/.test(m[2])) out.push(`npx ${m[2]}`);
  // The other ways to fetch and run a package in one step.
  if ((m = /\b(npm\s+exec|pnpm\s+dlx|yarn\s+dlx|bunx|pipx\s+run|uvx)\s+((?:-\S+\s+)*)([^\s-]\S*)/.exec(line)) && !/(@|==)\d+\.\d+\.\d+$/.test(m[3])) out.push(`${m[1].replace(/\s+/, " ")} ${m[3]}`);
  if ((m = /\bnpm\s+(?:install|i|add)\b([^|;&]*)/.exec(line))) for (const a of args(m[1])) if (!/@\d+\.\d+\.\d+$/.test(a)) out.push(`npm install ${a}`);
  if ((m = /\bpip3?\s+install\b([^|;&]*)/.exec(line))) for (const a of args(m[1])) if (!/==\d+(\.\d+)*$/.test(a)) out.push(`pip install ${a}`);
  if (/\bcurl\b.*\|\s*(?:ba)?sh\b/.test(line)) out.push("curl | sh");
  return out;
}

test("a job that can mint an OIDC token installs packages only at exact versions", () => {
  const bad = [];
  for (const w of workflows) {
    for (const j of jobsOf(w.text)) {
      if (!writes(j, "id-token")) continue;
      for (const line of j.body.split("\n")) for (const u of unpinned(line)) bad.push(`${w.file}: job ${j.name} has id-token: write and runs ${u}`);
    }
  }
  assert.deepEqual(bad, []);
});

test("unpinned: what the id-token rule catches", () => {
  assert.deepEqual(unpinned("for f in dist/*.vsix; do npx --yes ovsx publish \"$f\"; done"), ["npx ovsx"]);
  assert.deepEqual(unpinned("npx --yes ovsx@1.5.0 publish x"), []);
  assert.deepEqual(unpinned("npm install --no-audit --no-fund @vscode/vsce@4.1.1"), []);
  assert.deepEqual(unpinned("npm install @vscode/vsce"), ["npm install @vscode/vsce"]);
  assert.deepEqual(unpinned('python -m pip install "jsonschema>=4,<5"'), ['pip install "jsonschema>=4,<5"']);
  assert.deepEqual(unpinned("curl -fsSL https://x/install.sh | sh"), ["curl | sh"]);
  assert.deepEqual(unpinned("npm exec --yes ovsx -- publish x"), ["npm exec ovsx"]);
  assert.deepEqual(unpinned("pnpm dlx ovsx publish x"), ["pnpm dlx ovsx"]);
  assert.deepEqual(unpinned("bunx ovsx publish x"), ["bunx ovsx"]);
  assert.deepEqual(unpinned("uvx twine upload dist/*"), ["uvx twine"]);
  assert.deepEqual(unpinned("npm exec --yes ovsx@1.5.0 -- publish x"), []);
  assert.deepEqual(unpinned("uvx twine==6.1.0 upload dist/*"), []);
});

test("a job without its own permissions gets the workflow's", () => {
  const text = "name: x\npermissions:\n  contents: read\n  id-token: write\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: npx --yes ovsx publish f\n  b:\n    permissions:\n      contents: read\n    steps:\n      - run: echo\n";
  const [a, b] = jobsOf(text);
  assert.ok(writes(a, "id-token"), "job a inherits id-token: write");
  assert.ok(!writes(b, "id-token"), "job b has its own block");
  assert.ok(!writes(jobsOf("permissions:\n  contents: read\njobs:\n  c:\n    steps: []\n")[0], "contents"));
});

test("npx --yes in a job that can write or mint a token names an exact version", () => {
  const bad = [];
  for (const w of workflows) {
    for (const j of jobsOf(w.text)) {
      if (!writes(j, "contents") && !writes(j, "id-token") && !writes(j, "packages")) continue;
      for (const m of j.body.matchAll(/\bnpx\s+(?:--yes|-y)\s+(\S+)/g)) {
        if (!/@\d+\.\d+\.\d+$/.test(m[1])) bad.push(`${w.file}: job ${j.name} runs npx --yes ${m[1]} with no exact version`);
      }
    }
  }
  assert.deepEqual(bad, []);
});

test("called workflows get only the secrets they declare", () => {
  const bad = workflows.filter((w) => /^\s*secrets:\s*inherit\s*$/m.test(w.text)).map((w) => w.file);
  assert.deepEqual(bad, [], "secrets: inherit hands every repository secret to the called workflow");
});

test("the release attests provenance in its own job, and nothing else there holds id-token", () => {
  const release = workflows.find((w) => w.file === "release.yml");
  const jobs = jobsOf(release.text);
  const minting = jobs.filter((j) => writes(j, "id-token")).map((j) => j.name);
  assert.deepEqual(minting, ["provenance"]);
  const prov = jobs.find((j) => j.name === "provenance");
  assert.match(prov.body, /actions\/attest-build-provenance@/);
  assert.doesNotMatch(prov.body, /actions\/checkout@/, "the attestation job needs only the release artifacts");
  const ovsx = jobs.find((j) => /ovsx/.test(j.body));
  assert.ok(ovsx && !writes(ovsx, "contents"), "Open VSX publishing runs without repository write access");
});

/** Test files tracked in the repository (outside node_modules and vendored folders). */
function testFiles() {
  const out = execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8" });
  return out.split("\0").filter((f) => f && /(^|\/)[^/]+\.test\.(m?js|cjs)$/.test(f) && !f.includes("node_modules/"));
}

/** True when a workflow runs `file`: by path, by its path from a working-directory, or via `npm test` there. */
function runBy(file) {
  const all = workflows.map((w) => w.text).join("\n");
  if (all.includes(file)) return true;
  for (let d = posix.dirname(file); d !== "."; d = posix.dirname(d)) {
    const rel = posix.relative(d, file);
    const inDir = all.includes(`working-directory: ${d}`);
    if (inDir && new RegExp(`\\b${rel.replace(/[.*+?^${}()|[\]\\/]/g, "\\$&")}\\b`).test(all)) return true;
    const pkg = join(root, d, "package.json");
    if (inDir && existsSync(pkg)) {
      const script = JSON.parse(readFileSync(pkg, "utf8")).scripts?.test ?? "";
      if (script.includes(rel) && /\bnpm (?:run )?test\b/.test(all)) return true;
    }
  }
  return false;
}

test("every Node test file is run by some workflow", () => {
  const files = testFiles();
  assert.ok(files.includes("stop-hook.test.mjs"), "git ls-files works here");
  assert.deepEqual(
    files.filter((f) => !runBy(f)),
    [],
    "add these to a workflow (for example the identity or lean job in ci.yml)",
  );
});
