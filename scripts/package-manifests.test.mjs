// node --test scripts/package-manifests.test.mjs
//
// The Homebrew formula and Scoop manifest release.yml pushes: a fake 0.6.0
// release with real-looking checksums gives the right URLs and hashes, the
// live 0.5.15 files are reproduced byte for byte (so a bump changes only
// version, URL and hash lines), and missing checksums stop the bump.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { FORMULA_ASSETS, SCOOP_ASSETS, formula, readSums, scoop } from "./package-manifests.mjs";

const here = fileURLToPath(new URL(".", import.meta.url));
const script = join(here, "package-manifests.mjs");
const all = [...Object.values(FORMULA_ASSETS), ...Object.values(SCOOP_ASSETS), "throng-desktop-x86_64-unknown-linux-gnu.tar.gz"];
const hashOf = (name) => createHash("sha256").update(`throng 0.6.0 ${name}`).digest("hex");

/** A dist/ folder as the release job sees it: one <asset>.sha256 per archive. */
function fakeDist(names = all) {
  const d = mkdtempSync(join(tmpdir(), "throng-sums-"));
  for (const n of names) writeFileSync(join(d, `${n}.sha256`), `${hashOf(n)}  ${n}\n`);
  return d;
}

describe("package manifests", () => {
  it("reads sha256sum output from a folder and from SHA256SUMS", () => {
    const d = fakeDist();
    const sums = readSums(d);
    assert.equal(sums[SCOOP_ASSETS.arm64], hashOf(SCOOP_ASSETS.arm64));
    const file = join(d, "SHA256SUMS");
    writeFileSync(file, all.map((n) => `${hashOf(n)} *dist/${n}`).join("\r\n") + "\r\n");
    assert.deepEqual(readSums(file), sums);
  });

  it("points every URL at 0.6.0 with the release's own hashes", () => {
    const sums = readSums(fakeDist());
    const f = formula("v0.6.0", sums);
    assert.match(f, /^  version "0\.6\.0"$/m);
    for (const a of Object.values(FORMULA_ASSETS)) {
      assert.ok(f.includes(`url "https://github.com/Mattbusel/throng/releases/download/v0.6.0/${a}"\n      sha256 "${hashOf(a)}"`), a);
    }
    assert.doesNotMatch(f, /v0\.5/);
    const m = JSON.parse(scoop("0.6.0", sums));
    assert.equal(m.version, "0.6.0");
    for (const [k, a] of [["64bit", SCOOP_ASSETS.x64], ["arm64", SCOOP_ASSETS.arm64]]) {
      assert.equal(m.architecture[k].url, `https://github.com/Mattbusel/throng/releases/download/v0.6.0/${a}`);
      assert.equal(m.architecture[k].hash, hashOf(a));
      assert.equal(m.architecture[k].extract_dir, a.replace(/\.zip$/, ""));
      assert.equal(m.autoupdate.architecture[k].url, `https://github.com/Mattbusel/throng/releases/download/v$version/${a}`);
    }
    assert.equal(m.bin, "throng.exe");
  });

  it("reproduces the published 0.5.15 formula exactly", () => {
    const live = readFileSync(join(here, "testdata", "homebrew-throng-0.5.15.rb"), "utf8").replace(/\r\n/g, "\n");
    const sums = {};
    for (const [, u, h] of live.matchAll(/url "([^"]+)"\s+sha256 "([0-9a-f]{64})"/g)) sums[u.split("/").pop()] = h;
    assert.equal(formula("0.5.15", { ...sums, ...Object.fromEntries(Object.values(SCOOP_ASSETS).map((a) => [a, hashOf(a)])) }), live);
  });

  it("fixes the Scoop arm64 URL that pointed at v0.5.0, and changes nothing else", () => {
    const live = readFileSync(join(here, "testdata", "scoop-throng-0.5.15.json"), "utf8").replace(/\r\n/g, "\n");
    const old = JSON.parse(live);
    const sums = { [SCOOP_ASSETS.x64]: old.architecture["64bit"].hash, [SCOOP_ASSETS.arm64]: hashOf(SCOOP_ASSETS.arm64), ...Object.fromEntries(Object.values(FORMULA_ASSETS).map((a) => [a, hashOf(a)])) };
    const out = scoop("0.5.15", sums);
    const a = live.split("\n");
    const b = out.split("\n");
    assert.equal(a.length, b.length);
    const changed = a.map((l, i) => [l, b[i]]).filter(([x, y]) => x !== y);
    assert.deepEqual(changed, [
      [`            "url": "https://github.com/Mattbusel/throng/releases/download/v0.5.0/${SCOOP_ASSETS.arm64}",`, `            "url": "https://github.com/Mattbusel/throng/releases/download/v0.5.15/${SCOOP_ASSETS.arm64}",`],
      [`            "hash": "${old.architecture.arm64.hash}",`, `            "hash": "${hashOf(SCOOP_ASSETS.arm64)}",`],
    ]);
  });

  it("refuses a partial bump", () => {
    const sums = readSums(fakeDist(all.filter((n) => n !== SCOOP_ASSETS.arm64)));
    assert.throws(() => scoop("0.6.0", sums), /no sha256 for throng-aarch64-pc-windows-msvc\.zip/);
    assert.throws(() => formula("0.6.0", { ...sums, [FORMULA_ASSETS.macArm]: "abc" }), /bad sha256/);
    assert.throws(() => formula("0.6.0-rc.1", readSums(fakeDist())), /prereleases/);
  });

  it("writes into tap and bucket checkouts from the command line", () => {
    const root = mkdtempSync(join(tmpdir(), "throng-pm-"));
    const tap = join(root, "tap");
    const bucket = join(root, "bucket");
    mkdirSync(tap);
    mkdirSync(bucket);
    execFileSync(process.execPath, [script, "--version", "0.6.0", "--sums", fakeDist(), "--tap", tap, "--bucket", bucket]);
    assert.equal(readFileSync(join(tap, "Formula", "throng.rb"), "utf8"), formula("0.6.0", readSums(fakeDist())));
    assert.equal(JSON.parse(readFileSync(join(bucket, "bucket", "throng.json"), "utf8")).architecture.arm64.hash, hashOf(SCOOP_ASSETS.arm64));
    assert.throws(() => execFileSync(process.execPath, [script, "--version", "0.6.0", "--sums", fakeDist([])], { stdio: "pipe" }));
  });
});
