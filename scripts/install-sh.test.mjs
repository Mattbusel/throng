// node --test scripts/install-sh.test.mjs
//
// install.sh picks the release asset for each OS and CPU, end to end: a local
// folder of fake release assets (THRONG_DOWNLOAD_URL), `uname` and `sysctl`
// faked on PATH, and the installed binary run once. Also: the OpenWrt toolbox
// installer refuses a /usr/bin/throng without `throng worker` before it
// changes anything on the router. POSIX shells only.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const skip = process.platform === "win32" && "needs a POSIX sh, tar and uname";

const TARGETS = ["x86_64-apple-darwin", "aarch64-apple-darwin", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"];

function script(path, body) {
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
}

/** A folder of release assets: throng-<target>.tar.gz and its .sha256 for each target. */
function fakeRelease(dir) {
  for (const t of TARGETS) {
    const name = `throng-${t}`;
    mkdirSync(join(dir, name));
    script(join(dir, name, "throng"), `echo "throng 0.6.0 (${t})"`);
    execFileSync("tar", ["-czf", `${name}.tar.gz`, name], { cwd: dir });
    const sum = createHash("sha256").update(readFileSync(join(dir, `${name}.tar.gz`))).digest("hex");
    writeFileSync(join(dir, `${name}.tar.gz.sha256`), `${sum}  ${name}.tar.gz\n`);
  }
}

function setup(t) {
  const dir = mkdtempSync(join(tmpdir(), "throng-install-sh-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const dist = join(dir, "dist");
  mkdirSync(dist);
  fakeRelease(dist);
  return { dir, dist };
}

/** Runs install.sh as `os`/`arch` (and Rosetta when `translated`); returns its output and the installed binary's. */
function install({ dir, dist }, os, arch, translated = "0") {
  const fake = mkdtempSync(join(dir, "bin-"));
  script(join(fake, "uname"), `case "$1" in -s) echo ${os} ;; -m) echo ${arch} ;; *) echo ${os} ;; esac`);
  script(join(fake, "sysctl"), `echo ${translated}`);
  const home = mkdtempSync(join(dir, "home-"));
  const into = join(home, "bin");
  const r = spawnSync("sh", [join(root, "install.sh")], {
    encoding: "utf8",
    env: { ...process.env, PATH: `${fake}:${process.env.PATH}`, HOME: home, SHELL: "/bin/sh", THRONG_DOWNLOAD_URL: dist, THRONG_INSTALL_DIR: into, THRONG_NO_MODIFY_PATH: "1" },
  });
  const ran = r.status === 0 ? execFileSync(join(into, "throng"), ["--version"], { encoding: "utf8" }).trim() : null;
  return { ...r, ran };
}

test("install.sh: Intel Macs get throng-x86_64-apple-darwin", { skip }, (t) => {
  const s = setup(t);
  const r = install(s, "Darwin", "x86_64");
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /downloading throng-x86_64-apple-darwin/);
  assert.equal(r.ran, "throng 0.6.0 (x86_64-apple-darwin)");
});

test("install.sh: Apple silicon, also from an x86_64 shell under Rosetta, gets the native build", { skip }, (t) => {
  const s = setup(t);
  assert.equal(install(s, "Darwin", "arm64").ran, "throng 0.6.0 (aarch64-apple-darwin)");
  assert.equal(install(s, "Darwin", "x86_64", "1").ran, "throng 0.6.0 (aarch64-apple-darwin)");
});

test("install.sh: Linux gets the static musl builds", { skip }, (t) => {
  const s = setup(t);
  assert.equal(install(s, "Linux", "x86_64").ran, "throng 0.6.0 (x86_64-unknown-linux-musl)");
  assert.equal(install(s, "Linux", "aarch64").ran, "throng 0.6.0 (aarch64-unknown-linux-musl)");
  const r = install(s, "Linux", "riscv64");
  assert.equal(r.status, 1);
  assert.match(r.stderr, /no prebuilt binary for riscv64/);
});

test("toolbox install.sh: a throng without `worker` stops the install before anything changes", { skip: skip || (process.getuid?.() === 0 && "never run the router installer as root here") }, (t) => {
  const file = join(root, "crates/economy/openwrt/toolbox/install.sh");
  const text = readFileSync(file, "utf8");
  // The check must come before the first command that changes the system.
  const check = text.indexOf('"$NODE_BIN" worker --help');
  const first = text.search(/^(apk|mkdir|sed|uci|podman|cp|chmod|chown) /m);
  assert.ok(check > 0 && check < first, "the node-build check runs before the first change");
  const dir = mkdtempSync(join(tmpdir(), "throng-toolbox-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const release = join(dir, "throng");
  // The 0.6 release CLI: `throng worker` says which build has it and exits 2.
  script(release, `[ "$1" = worker ] && { echo "throng worker: not in this build. It is in the node build" >&2; exit 2; }; echo "throng 0.6.0"`);
  const r = spawnSync("sh", [file], { encoding: "utf8", env: { ...process.env, THRONG_NODE_BIN: release } });
  assert.equal(r.status, 1, r.stdout + r.stderr);
  assert.match(r.stderr, /has no 'throng worker'\. Install the node build first: throng from throng-node-<target>\.tar\.gz/);
  assert.doesNotMatch(r.stdout, /== packages/);
});
