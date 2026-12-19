// node --test scripts/identity-check.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { SENTENCE, SHORT_SENTENCE, SURFACES, bannedIn, cargoDescription, checkCommitLinks, checkHelp, checkPackageDescriptions, checkSurface, commitLinks, packageDescriptions, valuesAt } from "./identity-check.mjs";

// The environment for fixture git commands: no inherited GIT_* variables. Run
// from a git hook, GIT_DIR or GIT_INDEX_FILE would point these commands at the
// caller's repository and commit or check out there.
function fixtureEnv() {
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.toUpperCase().startsWith("GIT_")));
  return { ...env, GIT_AUTHOR_NAME: "fixture", GIT_AUTHOR_EMAIL: "fixture@example.invalid", GIT_COMMITTER_NAME: "fixture", GIT_COMMITTER_EMAIL: "fixture@example.invalid" };
}

// A throwaway repository: main with one commit, and a side branch with a
// commit main never merged (like a README linking an unmerged branch).
function fixtureRepo() {
  const dir = mkdtempSync(join(tmpdir(), "identity-check-"));
  const env = fixtureEnv();
  const git = (...args) => {
    const r = spawnSync("git", ["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", ...args], { cwd: dir, env, encoding: "utf8" });
    assert.equal(r.status, 0, `git ${args.join(" ")}: ${r.stderr}`);
    return r.stdout.trim();
  };
  git("init", "-q", "-b", "main");
  writeFileSync(join(dir, "a.txt"), "a\n");
  git("add", "a.txt");
  git("commit", "-q", "-m", "base");
  const base = git("rev-parse", "HEAD");
  git("checkout", "-q", "-b", "side");
  writeFileSync(join(dir, "b.txt"), "b\n");
  git("add", "b.txt");
  git("commit", "-q", "-m", "unmerged");
  const side = git("rev-parse", "HEAD");
  git("checkout", "-q", "main");
  return { dir, base, side, cleanup: () => rmSync(dir, { recursive: true, force: true }) };
}

const link = (sha, kind = "tree") => `https://github.com/Mattbusel/throng/${kind}/${sha}/bench/change`;

test("commit links: finds tree/blob/commit SHAs, ignores branch names and other repos", () => {
  const text = `[a](${link("e9fefe6d4afebddc5bd15e58733e67d122e14b00")}) [b](https://github.com/Mattbusel/throng/blob/4d5d466/README.md)
[c](https://github.com/Mattbusel/throng/commit/ABCDEF1234567) [d](https://github.com/Mattbusel/throng/tree/main/docs)
[e](https://github.com/Mattbusel/throng-action/tree/0123456789abcdef) [f](https://github.com/Mattbusel/throng/blob/v0.5.20/README.md)`;
  assert.deepEqual(commitLinks(text), ["e9fefe6d4afebddc5bd15e58733e67d122e14b00", "4d5d466", "abcdef1234567"]);
});

test("commit links: an unmerged commit and a made-up SHA are rejected, an ancestor passes", () => {
  const r = fixtureRepo();
  try {
    writeFileSync(join(r.dir, "README.md"), `ok ${link(r.base)}\n`);
    assert.deepEqual(checkCommitLinks(r.dir, ["README.md"]), []);

    writeFileSync(join(r.dir, "README.md"), `unmerged ${link(r.side)}\n`);
    const unmerged = checkCommitLinks(r.dir, ["README.md"]);
    assert.equal(unmerged.length, 1);
    assert.match(unmerged[0], /not an ancestor of HEAD/);

    const fake = "0123456789abcdef0123456789abcdef01234567";
    writeFileSync(join(r.dir, "README.md"), `fake ${link(fake, "commit")}\n`);
    const made = checkCommitLinks(r.dir, ["README.md"]);
    assert.equal(made.length, 1);
    assert.match(made[0], new RegExp(fake));
  } finally {
    r.cleanup();
  }
});

test("commit links: without git the check reports a problem instead of crashing", () => {
  const dir = mkdtempSync(join(tmpdir(), "identity-check-"));
  const path = { PATH: process.env.PATH, Path: process.env.Path };
  try {
    writeFileSync(join(dir, "README.md"), `${link("0123456789abcdef0123456789abcdef01234567")}\n`);
    process.env.PATH = "";
    if (path.Path !== undefined) process.env.Path = "";
    const problems = checkCommitLinks(dir, ["README.md"]);
    assert.equal(problems.length, 1, problems.join("\n"));
    assert.match(problems[0], /cannot run git/);
  } finally {
    for (const [k, v] of Object.entries(path)) if (v !== undefined) process.env[k] = v;
    rmSync(dir, { recursive: true, force: true });
  }
});

test("banned phrases: superseded identities only; the tagline stays allowed", () => {
  assert.deepEqual(bannedIn("Be a throng of one."), []);
  assert.deepEqual(bannedIn(SENTENCE), []);
  assert.deepEqual(bannedIn("Don\u2019t rent intelligence. Own the swarm."), ["Own the swarm", "Don't rent intelligence"]);
  assert.deepEqual(bannedIn("# Throng · 21,534 edits"), ["21,534"]);
  assert.deepEqual(bannedIn("AI gives one person a one-person organization"), ["one-person organization"]);
  assert.deepEqual(bannedIn("Build the preview CLI for `throng change`."), ["`throng change` (unshipped command)"]);
  assert.deepEqual(bannedIn("throng is the open-source coding agent that hands back only the changes your tests verified."), ["hands back only the changes your tests verified"]);
});

test("surfaces: manifests must start with the sentence, READMEs must carry it before the first ## heading", () => {
  const json = { file: "plugin.json", kind: "json", paths: ["description", "plugins.*.description"] };
  const good = JSON.stringify({ description: `${SENTENCE} Extra.`, plugins: [{ description: SENTENCE }] });
  assert.deepEqual(checkSurface(json, good), []);
  const bad = JSON.stringify({ description: "Own the swarm.", plugins: [{ description: `Intro. ${SENTENCE}` }] });
  const problems = checkSurface(json, bad);
  assert.equal(problems.length, 3, problems.join("\n"));
  assert.deepEqual(checkSurface(json, JSON.stringify({ plugins: [] })), ["plugin.json: no description", "plugin.json: no plugins.*.description"]);

  const readme = { file: "README.md", kind: "head" };
  assert.deepEqual(checkSurface(readme, `# throng\n\n**${SENTENCE}**\n\nBe a throng of one.\n\n## Install\n`), []);
  assert.equal(checkSurface(readme, `# throng\n\n## Install\n\n${SENTENCE}\n`).length, 1);

  const cargo = { file: "crates/x/Cargo.toml", kind: "cargo" };
  const toml = `[package]\nname = "x"\ndescription = "${SENTENCE} This crate: the \\"engine\\"."\n\n[dependencies]\ndescription = "not this one"\n`;
  assert.equal(cargoDescription(toml), `${SENTENCE} This crate: the "engine".`);
  assert.deepEqual(checkSurface(cargo, toml), []);
  assert.equal(checkSurface(cargo, `[package]\nname = "x"\n`).length, 1);
});

test("valuesAt: dotted paths with * over arrays", () => {
  const o = { a: { b: "x" }, list: [{ d: 1 }, { d: 2 }, {}] };
  assert.deepEqual(valuesAt(o, "a.b"), ["x"]);
  assert.deepEqual(valuesAt(o, "list.*.d"), [1, 2]);
  assert.deepEqual(valuesAt(o, "missing.x"), []);
});

test("throng --help: the sentence first, at most 12 commands", () => {
  const rows = (n) => Array.from({ length: n }, (_, i) => `  cmd${i}  does ${i}`).join("\n");
  const help = (first, n) => `${first}\n\nUsage: throng [OPTIONS] [COMMAND]\n\nCommands:\n${rows(n)}\n\nOptions:\n  -h, --help  Print help\n`;
  assert.deepEqual(checkHelp(help(SENTENCE, 12)), []);
  assert.equal(checkHelp(help(SENTENCE, 13)).length, 1);
  assert.match(checkHelp(help("A Rust agent harness for swarm scale.", 3))[0], /first line/);
  assert.deepEqual(checkHelp(help(SENTENCE, 2).replace("\n\nUsage", "\nOwn the swarm.\n\nUsage")), ['throng --help: superseded identity "Own the swarm"']);
  // No "Commands:" section: the cap cannot pass on an empty count.
  assert.match(checkHelp(`${SENTENCE}\n\nUsage: throng [OPTIONS]\n\nSubcommands:\n${rows(40)}\n`).join("\n"), /no "Commands:" section/);
});

test("cli: --help-only or --bin without a path fails instead of skipping the --help check", () => {
  const script = fileURLToPath(new URL("./identity-check.mjs", import.meta.url));
  for (const args of [["--help-only"], ["--bin"], ["--help-only", "--bin"]]) {
    const r = spawnSync(process.execPath, [script, ...args], { encoding: "utf8" });
    assert.notEqual(r.status, 0, `${args.join(" ")}: ${r.stdout}${r.stderr}`);
    assert.match(r.stderr, /needs the path of the throng binary/);
  }
});

test("fixture repositories ignore GIT_DIR and GIT_INDEX_FILE from a calling git hook", () => {
  const decoy = fixtureRepo();
  const saved = { GIT_DIR: process.env.GIT_DIR, GIT_INDEX_FILE: process.env.GIT_INDEX_FILE };
  const state = () => {
    const run = (...args) => spawnSync("git", args, { cwd: decoy.dir, env: fixtureEnv(), encoding: "utf8" }).stdout.trim();
    return { head: run("rev-parse", "HEAD"), branch: run("branch", "--show-current"), status: run("status", "--porcelain"), commits: run("rev-list", "--all", "--count") };
  };
  let inner;
  try {
    const before = state();
    try {
      process.env.GIT_DIR = join(decoy.dir, ".git");
      process.env.GIT_INDEX_FILE = join(decoy.dir, ".git", "index");
      inner = fixtureRepo();
    } finally {
      for (const [k, v] of Object.entries(saved)) {
        if (v === undefined) delete process.env[k];
        else process.env[k] = v;
      }
    }
    assert.deepEqual(state(), before, "the caller's repository must be untouched");
    assert.ok(existsSync(join(inner.dir, ".git")), "the fixture is a repository of its own");
  } finally {
    inner?.cleanup();
    decoy.cleanup();
  }
});

test("surfaces: the ACP registry entry carries the sentence", () => {
  const acp = SURFACES.find((s) => s.file === "packaging/acp/throng/agent.json");
  assert.ok(acp, "agent.json is a surface");
  const old = JSON.stringify({ description: "The open-source coding agent that only hands back changes your tests verified. Runs on your Claude plan." });
  assert.equal(checkSurface(acp, old).length, 1);
  assert.deepEqual(checkSurface(acp, readFileSync(new URL("../packaging/acp/throng/agent.json", import.meta.url), "utf8")), []);
});

test("package managers: the Homebrew desc is the short sentence and the Scoop description starts with the sentence", () => {
  assert.equal(SENTENCE, `throng is the ${SHORT_SENTENCE[0].toLowerCase()}${SHORT_SENTENCE.slice(1)}.`, "the short form is the same sentence");
  assert.ok(SHORT_SENTENCE.length <= 80 && !SHORT_SENTENCE.endsWith("."), "Homebrew desc rules");
  assert.deepEqual(checkPackageDescriptions(packageDescriptions()), []);
  const old = "Coding agents that only hand back changes your build and tests passed";
  const problems = checkPackageDescriptions({ formula: old, scoop: `${old} (terminal, desktop app, MCP server).` });
  assert.equal(problems.length, 2, problems.join("\n"));
  assert.match(problems[0], /^Homebrew formula: desc is/);
  assert.match(problems[1], /^Scoop manifest: description does not start with the product sentence/);
});
