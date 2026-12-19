#!/usr/bin/env node
// Homebrew formula and Scoop manifest for one throng release.
//
//   node scripts/package-manifests.mjs --version 0.6.0 --sums dist \
//     [--tap <homebrew-tap checkout>] [--bucket <scoop-bucket checkout>] [--repo Mattbusel/throng]
//
// --sums is a SHA256SUMS file or a folder of <asset>.sha256 files (both in
// `sha256sum` format). The formula goes to <tap>/Formula/throng.rb and the
// manifest to <bucket>/bucket/throng.json; without --tap/--bucket both are
// printed. Every URL points at the given version (the Scoop arm64 URL
// included), and a missing or malformed checksum is an error: no partial bump.
// release.yml runs this after a release; scripts/package-manifests.test.mjs
// checks it.

import { readFileSync, readdirSync, statSync, mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const FORMULA_ASSETS = {
  macArm: "throng-aarch64-apple-darwin.tar.gz",
  macIntel: "throng-x86_64-apple-darwin.tar.gz",
  linuxIntel: "throng-x86_64-unknown-linux-musl.tar.gz",
  linuxArm: "throng-aarch64-unknown-linux-musl.tar.gz",
};
export const SCOOP_ASSETS = {
  x64: "throng-x86_64-pc-windows-msvc.zip",
  arm64: "throng-aarch64-pc-windows-msvc.zip",
};

/** Map asset file name -> sha256 from a SHA256SUMS file or a folder of .sha256 files. */
export function readSums(path) {
  const text = statSync(path).isDirectory()
    ? readdirSync(path).filter((f) => f.endsWith(".sha256")).sort().map((f) => readFileSync(join(path, f), "utf8")).join("\n")
    : readFileSync(path, "utf8");
  const sums = {};
  for (const line of text.split(/\r?\n/)) {
    const m = line.trim().match(/^([0-9a-fA-F]+)\s+\*?(?:.*[\\/])?([^\\/\s]+)$/);
    if (m) sums[m[2]] = m[1].toLowerCase();
  }
  return sums;
}

export function normalizeVersion(v) {
  const s = String(v ?? "").trim().replace(/^v/, "");
  if (!/^\d+\.\d+\.\d+$/.test(s)) throw new Error(`version must look like 0.6.0 (got "${v}"); prereleases are not published to package managers`);
  return s;
}

function sha(sums, asset) {
  const h = sums[asset];
  if (!h) throw new Error(`no sha256 for ${asset}`);
  if (!/^[0-9a-f]{64}$/.test(h)) throw new Error(`bad sha256 for ${asset}: ${h}`);
  return h;
}

const url = (repo, version, asset) => `https://github.com/${repo}/releases/download/v${version}/${asset}`;

// The product sentence (scripts/identity-check.mjs checks both). Homebrew wants
// a fragment: no leading formula name, no final period, at most 80 characters.
export const FORMULA_DESC = "Open-source coding agent that hands back only the changes your tests verified";
export const SCOOP_DESCRIPTION = "throng is the open-source coding agent that hands back only the changes your tests verified. Terminal, desktop app and MCP server.";

export function formula(version, sums, repo = "Mattbusel/throng") {
  const v = normalizeVersion(version);
  const a = FORMULA_ASSETS;
  return `class Throng < Formula
  desc "${FORMULA_DESC}"
  homepage "https://github.com/${repo}"
  version "${v}"
  license "MIT"

  on_macos do
    on_arm do
      url "${url(repo, v, a.macArm)}"
      sha256 "${sha(sums, a.macArm)}"
    end
    on_intel do
      url "${url(repo, v, a.macIntel)}"
      sha256 "${sha(sums, a.macIntel)}"
    end
  end

  on_linux do
    on_intel do
      url "${url(repo, v, a.linuxIntel)}"
      sha256 "${sha(sums, a.linuxIntel)}"
    end
    on_arm do
      url "${url(repo, v, a.linuxArm)}"
      sha256 "${sha(sums, a.linuxArm)}"
    end
  end

  def install
    bin.install "throng"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/throng --version")
  end
end
`;
}

export function scoop(version, sums, repo = "Mattbusel/throng") {
  const v = normalizeVersion(version);
  const arch = (asset) => ({ url: url(repo, v, asset), hash: sha(sums, asset), extract_dir: asset.replace(/\.zip$/, "") });
  const auto = (asset) => ({ url: `https://github.com/${repo}/releases/download/v$version/${asset}`, extract_dir: asset.replace(/\.zip$/, ""), hash: { url: "$url.sha256" } });
  const m = {
    version: v,
    description: SCOOP_DESCRIPTION,
    homepage: `https://github.com/${repo}`,
    license: "MIT",
    architecture: { "64bit": arch(SCOOP_ASSETS.x64), arm64: arch(SCOOP_ASSETS.arm64) },
    bin: "throng.exe",
    checkver: { github: `https://github.com/${repo}` },
    autoupdate: { architecture: { "64bit": auto(SCOOP_ASSETS.x64), arm64: auto(SCOOP_ASSETS.arm64) } },
  };
  return JSON.stringify(m, null, 4) + "\n";
}

function args(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    if (!k.startsWith("--")) throw new Error(`unexpected argument ${k}`);
    out[k.slice(2)] = argv[++i];
  }
  return out;
}

function main() {
  const a = args(process.argv.slice(2));
  if (!a.version || !a.sums) throw new Error("usage: package-manifests.mjs --version X.Y.Z --sums <SHA256SUMS or folder> [--tap DIR] [--bucket DIR] [--repo owner/name]");
  const sums = readSums(a.sums);
  const repo = a.repo || "Mattbusel/throng";
  const f = formula(a.version, sums, repo);
  const s = scoop(a.version, sums, repo);
  if (a.tap) {
    mkdirSync(join(a.tap, "Formula"), { recursive: true });
    writeFileSync(join(a.tap, "Formula", "throng.rb"), f);
  }
  if (a.bucket) {
    mkdirSync(join(a.bucket, "bucket"), { recursive: true });
    writeFileSync(join(a.bucket, "bucket", "throng.json"), s);
  }
  if (!a.tap && !a.bucket) process.stdout.write(`${f}\n${s}`);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  try {
    main();
  } catch (e) {
    console.error(`package-manifests: ${e.message}`);
    process.exit(1);
  }
}

