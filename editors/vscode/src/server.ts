// Find the throng binary and run `throng serve` for one workspace. No vscode
// imports here, so the test in test/ can drive it with plain Node.

import { spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { accessSync, chmodSync, constants, existsSync, statSync } from "node:fs";
import { createServer } from "node:net";
import { homedir } from "node:os";
import { delimiter, join } from "node:path";

export const EXE = process.platform === "win32" ? "throng.exe" : "throng";

/** One-line installs, shown when no binary is found. */
export const INSTALL = {
  windows: "irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex",
  unix: "curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh",
  cargo: "cargo install throng",
};

export function installCommand(): string {
  return process.platform === "win32" ? INSTALL.windows : INSTALL.unix;
}

export interface Found {
  path: string;
  source: "setting" | "bundled" | "path" | "cargo";
}

const isFile = (p: string) => {
  try {
    return existsSync(p) && statSync(p).isFile();
  } catch {
    return false;
  }
};

/** Setting, then the binary bundled with the extension (bin/<platform>-<arch>/),
 *  then PATH, then ~/.cargo/bin. */
export function findThrong(setting: string | undefined, extensionDir: string, env: NodeJS.ProcessEnv = process.env): Found | null {
  const s = (setting ?? "").trim().replace(/^~(?=$|[\\/])/, homedir());
  if (s) return isFile(s) ? { path: s, source: "setting" } : null;
  const bundled = join(extensionDir, "bin", `${process.platform}-${process.arch}`, EXE);
  if (isFile(bundled)) {
    // A VSIX does not always keep the executable bit.
    if (process.platform !== "win32") {
      try {
        accessSync(bundled, constants.X_OK);
      } catch {
        try {
          chmodSync(bundled, 0o755);
        } catch {
          /* read-only install: spawn reports it */
        }
      }
    }
    return { path: bundled, source: "bundled" };
  }
  const exts = process.platform === "win32" ? (env.PATHEXT ?? ".EXE;.CMD;.BAT").split(";").filter(Boolean) : [""];
  for (const dir of (env.PATH ?? env.Path ?? "").split(delimiter)) {
    if (!dir) continue;
    for (const ext of exts) {
      const p = join(dir.replace(/^"|"$/g, ""), process.platform === "win32" ? `throng${ext.toLowerCase()}` : "throng");
      if (isFile(p)) return { path: p, source: "path" };
    }
  }
  const cargo = join(env.CARGO_HOME ?? join(homedir(), ".cargo"), "bin", EXE);
  if (isFile(cargo)) return { path: cargo, source: "cargo" };
  return null;
}

export interface ServeOptions {
  exe: string;
  cwd: string;
  env: NodeJS.ProcessEnv;
  dataDir?: string;
  log?: (line: string) => void;
  timeoutMs?: number;
}

export interface Listening {
  port: number;
  url: string;
  version: string;
}

/** A free localhost port, for binaries too old to report the one they picked. */
function freePort(): Promise<number> {
  return new Promise((ok, err) => {
    const s = createServer();
    s.once("error", err);
    s.listen(0, "127.0.0.1", () => {
      const a = s.address();
      s.close(() => ok(typeof a === "object" && a ? a.port : 0));
    });
  });
}

export class ThrongServer {
  readonly token = randomBytes(18).toString("base64url");
  port = 0;
  url = "";
  version = "";
  private proc: ChildProcess | null = null;
  private exited = false;
  onExit: (code: number | null) => void = () => {};

  constructor(private o: ServeOptions) {}

  get base(): string {
    return `http://127.0.0.1:${this.port}`;
  }

  get running(): boolean {
    return !!this.proc && !this.exited;
  }

  /** Start `throng serve --port 0` and wait for its JSON "listening" line.
   *  Falls back to a fixed free port for binaries that predate it. */
  async start(): Promise<Listening> {
    try {
      return await this.spawn(["serve", "--port", "0", `--token=${this.token}`, "--exit-with-stdin"], true);
    } catch (e) {
      if (!/unexpected argument|exit-with-stdin|did not report/i.test(String(e))) throw e;
      this.o.log?.("this throng predates --exit-with-stdin; using a fixed port");
      const port = await freePort();
      return this.spawn(["serve", "--port", String(port), `--token=${this.token}`], false, port);
    }
  }

  private spawn(args: string[], wantJson: boolean, fixedPort?: number): Promise<Listening> {
    if (this.o.dataDir) args.push("--data-dir", this.o.dataDir);
    this.exited = false;
    const p = spawn(this.o.exe, args, { cwd: this.o.cwd, env: this.o.env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
    this.proc = p;
    let out = "";
    let errText = "";
    return new Promise<Listening>((ok, fail) => {
      let done = false;
      const finish = (v: Listening | Error) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        if (v instanceof Error) fail(v);
        else ok(v);
      };
      const timer = setTimeout(() => finish(new Error(`throng serve did not report a port within ${(this.o.timeoutMs ?? 20000) / 1000}s.\n${errText.slice(-600)}`)), this.o.timeoutMs ?? 20000);
      p.stdout!.setEncoding("utf8");
      p.stdout!.on("data", (d: string) => {
        out += d;
        let i: number;
        while ((i = out.indexOf("\n")) >= 0) {
          const line = out.slice(0, i).trim();
          out = out.slice(i + 1);
          if (line) this.o.log?.(line);
          if (wantJson && line.startsWith("{")) {
            try {
              const j = JSON.parse(line) as { event?: string; port?: number; url?: string; version?: string };
              if (j.event === "listening" && j.port) {
                this.port = j.port;
                this.url = j.url ?? `${this.base}/?token=${this.token}`;
                this.version = j.version ?? "";
                finish({ port: j.port, url: this.url, version: this.version });
              }
            } catch {
              /* not our line */
            }
          } else if (!wantJson && /throng bridge: http/.test(line)) {
            this.port = fixedPort!;
            this.url = `${this.base}/?token=${this.token}`;
            finish({ port: this.port, url: this.url, version: "" });
          } else if (wantJson && /throng bridge: http:\/\/127\.0\.0\.1:0\//.test(line)) {
            finish(new Error("throng did not report its port (old binary)"));
          }
        }
      });
      p.stderr!.setEncoding("utf8");
      p.stderr!.on("data", (d: string) => {
        errText += d;
        for (const l of d.split(/\r?\n/)) if (l.trim()) this.o.log?.(l);
      });
      p.on("error", (e) => finish(e));
      p.on("exit", (code) => {
        this.exited = true;
        finish(new Error(`throng serve exited with code ${code}.\n${errText.slice(-800)}`));
        this.onExit(code);
      });
    });
  }

  stop() {
    const p = this.proc;
    this.proc = null;
    if (!p || this.exited) return;
    try {
      p.stdin?.end();
    } catch {
      /* already closed */
    }
    // stdin closing ends a current bridge; kill covers older ones.
    setTimeout(() => {
      if (!this.exited) p.kill();
    }, 1500);
  }
}
