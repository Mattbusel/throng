#!/usr/bin/env node
// One product sentence on every surface, no superseded identity, and no link to
// a commit that this branch does not contain.
//
//   node scripts/identity-check.mjs                     manifests, READMEs, banned phrases, commit links
//   node scripts/identity-check.mjs --bin <throng>      the same, plus the first line of `throng --help`
//   node scripts/identity-check.mjs --help-only <throng>   only `throng --help`
//
// The commit-link check needs full history (actions/checkout with fetch-depth: 0).
// Exit 0 when everything holds, 1 with one line per problem otherwise.

import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { FORMULA_ASSETS, SCOOP_ASSETS, formula, scoop } from "./package-manifests.mjs";

export const SENTENCE = "throng is the open-source coding agent that proves a change before it says done.";

// The same sentence where a listing wants a fragment (Homebrew's `desc`: no
// leading product name, no final period, at most 80 characters).
export const SHORT_SENTENCE = "Open-source coding agent that proves a change before it says done";

// Superseded identities, never again on a listed surface. The tagline
// "Be a throng of one." is current and is not on this list.
export const BANNED = [
  // 0.6.0 writes a turn's best attempt even when it is not verified (apply policy best), so this one is no longer true.
  { label: "hands back only the changes your tests verified", re: /hands back only the changes your tests verified/i },
  { label: "21,534", re: /21,534/ },
  { label: "Own the swarm", re: /own the swarm/i },
  { label: "Don't rent intelligence", re: /don['\u2019]?t rent intelligence/i },
  { label: "one-person organization", re: /one[- ]person organi[sz]ation/i },
  { label: "`throng change` (unshipped command)", re: /`throng change`/ },
];

// Where the sentence must appear. `json`: each dotted path (`*` = every array
// item) must start with the sentence. `head`: the text before the first `## `
// heading must contain it. `text`: the file must contain it.
export const SURFACES = [
  { file: "README.md", kind: "head" },
  { file: "editors/vscode/README.md", kind: "head" },
  { file: "editors/vscode/package.json", kind: "json", paths: ["description"] },
  { file: ".claude-plugin/marketplace.json", kind: "json", paths: ["description", "plugins.*.description"] },
  { file: "editors/claude-code/.claude-plugin/plugin.json", kind: "json", paths: ["description"] },
  { file: "editors/claude-code-directory/.claude-plugin/plugin.json", kind: "json", paths: ["description"] },
  { file: "plugins/throng-review/.claude-plugin/plugin.json", kind: "json", paths: ["description"] },
  { file: "plugins/throng-review/plugin.json", kind: "json", paths: ["description"] },
  { file: "crates/app/tauri.conf.json", kind: "json", paths: ["bundle.shortDescription"] },
  // The ACP registry entry Zed and JetBrains list.
  { file: "packaging/acp/throng/agent.json", kind: "json", paths: ["description"] },
  // clap's `about`, the first line of `throng --help` (checked from the binary with --bin).
  { file: "crates/app/src/help.rs", kind: "text" },
];

/** Collapse whitespace so wrapped Markdown and JSON compare alike. */
const norm = (s) => String(s).replace(/\s+/g, " ").trim();

/** Values at a dotted path; `*` fans out over an array. */
export function valuesAt(obj, path) {
  let cur = [obj];
  for (const key of path.split(".")) {
    cur = cur.flatMap((v) => (key === "*" ? (Array.isArray(v) ? v : []) : v != null && typeof v === "object" && key in v ? [v[key]] : []));
  }
  return cur;
}

/** The `[package] description` of a Cargo.toml, or null. */
export function cargoDescription(toml) {
  const pkg = toml.split(/^\[/m).find((s) => s.startsWith("package]"));
  const m = pkg && pkg.match(/^description\s*=\s*"((?:[^"\\]|\\.)*)"/m);
  return m ? m[1].replace(/\\(["\\])/g, "$1") : null;
}

/** Problems for one surface; `text` is the file's content. */
export function checkSurface(surface, text) {
  const out = [];
  const where = surface.file;
  if (surface.kind === "json" || surface.kind === "cargo") {
    let values;
    if (surface.kind === "cargo") {
      const d = cargoDescription(text);
      values = d === null ? [] : [d];
    } else {
      let obj;
      try {
        obj = JSON.parse(text);
      } catch (e) {
        return [`${where}: not valid JSON (${e.message})`];
      }
      values = surface.paths.flatMap((p) => {
        const v = valuesAt(obj, p);
        if (!v.length) out.push(`${where}: no ${p}`);
        return v.map((x) => [p, x]);
      });
    }
    for (const entry of values) {
      const [p, v] = Array.isArray(entry) ? entry : ["description", entry];
      if (!norm(v).startsWith(SENTENCE)) out.push(`${where}: ${p} does not start with the product sentence: ${JSON.stringify(norm(v).slice(0, 90))}`);
    }
    if (surface.kind === "cargo" && !values.length) out.push(`${where}: no [package] description`);
  } else if (surface.kind === "head") {
    const head = text.split(/^## /m)[0];
    if (!norm(head).includes(SENTENCE)) out.push(`${where}: the product sentence is not in the first block (before the first ## heading)`);
  } else if (!norm(text).includes(SENTENCE)) {
    out.push(`${where}: the product sentence is missing`);
  }
  for (const b of bannedIn(text)) out.push(`${where}: superseded identity "${b}"`);
  return out;
}

/** Labels of the banned phrases found in `text`. */
export function bannedIn(text) {
  return BANNED.filter((b) => b.re.test(text)).map((b) => b.label);
}

/** Commit SHAs in github.com/Mattbusel/throng tree/blob/commit links. */
export function commitLinks(text) {
  const re = /https?:\/\/github\.com\/mattbusel\/throng\/(?:tree|blob|commit)\/([0-9a-f]{7,40})(?![0-9a-z_.-])/gi;
  return [...String(text).matchAll(re)].map((m) => m[1].toLowerCase());
}

const git = (root, args) => spawnSync("git", args, { cwd: root, encoding: "utf8" });

/** Problems for commit links in `files` (relative to `root`) that HEAD does not contain. */
export function checkCommitLinks(root, files) {
  const out = [];
  const links = files.flatMap((f) => commitLinks(readFileSync(join(root, f), "utf8")).map((sha) => [f, sha]));
  if (!links.length) return out;
  const shallow = git(root, ["rev-parse", "--is-shallow-repository"]);
  if (shallow.error) return [`commit links: cannot run git (${shallow.error.message}) to check ${links.length} link(s)`];
  if (shallow.stdout.trim() === "true") {
    return [`commit links: this checkout is shallow; fetch full history (actions/checkout fetch-depth: 0) to check ${links.length} link(s)`];
  }
  for (const [f, sha] of links) {
    const r = git(root, ["merge-base", "--is-ancestor", sha, "HEAD"]);
    if (r.status === 0) continue;
    out.push(`${f}: links commit ${sha}, which ${r.status === 1 ? "is not an ancestor of HEAD (unmerged)" : "is not in this repository"}`);
  }
  return out;
}

/** Problems with `throng --help` output. */
export function checkHelp(help, max = 12) {
  const out = [];
  const first = String(help).split(/\r?\n/)[0];
  if (first !== SENTENCE) out.push(`throng --help: first line is ${JSON.stringify(first)}, not the product sentence`);
  const lines = String(help).split(/\r?\n/);
  const start = lines.findIndex((l) => l.trim() === "Commands:");
  // Without the section the command cap would pass on nothing.
  if (start < 0) out.push(`throng --help: no "Commands:" section, so the ${max}-command cap cannot be checked`);
  const cmds = [];
  for (const l of start < 0 ? [] : lines.slice(start + 1)) {
    if (!l.trim()) break;
    if (/^ {2}\S/.test(l)) cmds.push(l.trim().split(/\s+/)[0]);
  }
  if (cmds.length > max) out.push(`throng --help: ${cmds.length} commands listed (at most ${max}): ${cmds.join(", ")}`);
  for (const b of bannedIn(help)) out.push(`throng --help: superseded identity "${b}"`);
  return out;
}

/** The Homebrew `desc` and Scoop `description` release.yml publishes (scripts/package-manifests.mjs). */
export function packageDescriptions() {
  const sums = Object.fromEntries([...Object.values(FORMULA_ASSETS), ...Object.values(SCOOP_ASSETS)].map((a) => [a, "0".repeat(64)]));
  const desc = formula("0.0.0", sums).match(/^ {2}desc "(.*)"$/m)?.[1] ?? null;
  return { formula: desc, scoop: JSON.parse(scoop("0.0.0", sums)).description };
}

/** Problems with the package-manager descriptions. */
export function checkPackageDescriptions(d) {
  const out = [];
  if (d.formula !== SHORT_SENTENCE) out.push(`Homebrew formula: desc is ${JSON.stringify(d.formula)}, not the short product sentence ${JSON.stringify(SHORT_SENTENCE)}`);
  if (!norm(d.scoop).startsWith(SENTENCE)) out.push(`Scoop manifest: description does not start with the product sentence: ${JSON.stringify(norm(d.scoop).slice(0, 90))}`);
  for (const [where, text] of [["Homebrew formula", d.formula], ["Scoop manifest", d.scoop]]) for (const b of bannedIn(String(text))) out.push(`${where}: superseded identity "${b}"`);
  return out;
}

/** Every surface in the repository at `root`: manifests, READMEs, crates, links. */
export function checkRepo(root) {
  const out = [];
  const surfaces = [...SURFACES];
  const crates = join(root, "crates");
  if (existsSync(crates)) {
    for (const d of readdirSync(crates).sort()) {
      if (existsSync(join(crates, d, "Cargo.toml"))) surfaces.push({ file: `crates/${d}/Cargo.toml`, kind: "cargo" });
    }
  }
  for (const s of surfaces) {
    const p = join(root, s.file);
    if (!existsSync(p)) {
      out.push(`${s.file}: missing`);
      continue;
    }
    out.push(...checkSurface(s, readFileSync(p, "utf8")));
  }
  out.push(...checkPackageDescriptions(packageDescriptions()));
  const readmes = ["README.md"];
  const editors = join(root, "editors");
  if (existsSync(editors)) {
    for (const d of readdirSync(editors).sort()) if (existsSync(join(editors, d, "README.md"))) readmes.push(`editors/${d}/README.md`);
  }
  out.push(...checkCommitLinks(root, readmes.filter((f) => existsSync(join(root, f)))));
  return out;
}

/** `<bin> --help` without colors. */
export function helpOf(bin) {
  const r = spawnSync(bin, ["--help"], { encoding: "utf8", env: { ...process.env, NO_COLOR: "1" } });
  if (r.error || r.status !== 0) throw new Error(`${bin} --help failed: ${r.error?.message ?? r.stderr}`);
  return r.stdout;
}

function main(argv) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const flag = (name) => {
    const i = argv.indexOf(name);
    if (i < 0) return undefined;
    const value = argv[i + 1];
    // A missing path (an empty CI variable) must fail, not skip the --help check.
    if (!value || value.startsWith("--")) throw new Error(`${name} needs the path of the throng binary`);
    return value;
  };
  let helpOnly, bin;
  try {
    helpOnly = flag("--help-only");
    bin = helpOnly ?? flag("--bin");
  } catch (e) {
    console.error(`identity: ${e.message}`);
    return 2;
  }
  const problems = helpOnly ? [] : checkRepo(root);
  if (bin) problems.push(...checkHelp(helpOf(bin)));
  if (problems.length) {
    for (const p of problems) console.error(`identity: ${p}`);
    console.error(`identity: ${problems.length} problem(s). The sentence is: ${SENTENCE}`);
    return 1;
  }
  console.log(`identity: ok (${helpOnly ? "throng --help" : `${SURFACES.length} surfaces, crate descriptions, Homebrew and Scoop descriptions, commit links${bin ? ", throng --help" : ""}`})`);
  return 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  process.exitCode = main(process.argv.slice(2));
}
