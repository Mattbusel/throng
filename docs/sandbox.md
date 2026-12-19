# Job sandbox

Every command throng runs for an agent (checks, `run` tool commands, warm-up builds) runs inside an OS sandbox. A swarm can work on a repo nobody has reviewed: its tests and build scripts cannot write your files, read your keys or reach the internet.

## Levels

| Level | What it does |
| --- | --- |
| `off` | No OS sandbox. Jobs still run in a job object or process group, off screen, with the offline environment. |
| `standard` (default) | Writes only in the job's slot (source copy and target dir), a per-slot scratch dir and temp. Your secret files cannot be read. Secret environment variables are removed. Offline jobs reach loopback only. |
| `strict` | Standard, plus reads limited to the repo, toolchains and system folders, plus a seccomp filter on Linux. |

`throng sandbox` prints the level and what enforces it for the current repo.

Set it with `THRONG_SANDBOX=off|standard|strict`, or at the top of `.throng/config.toml` or the user config (`~/.config/throng/config.toml`, Windows `%APPDATA%\throng\config.toml`):

```toml
sandbox = "strict"
```

The environment wins, then the repo file, then the user file. Check results say what is active: `PASS test, 4 passed (...) in 812 ms; sandbox standard (landlock v7, netns loopback only)`.

The level is part of the cache key, so switching it re-runs checks.

## Secrets

Hidden from jobs, under your home: `.ssh`, `.aws`, `.azure`, `.config/gh`, `.config/gcloud`, `.docker`, `.gnupg`, `.kube`, `.npmrc`, `.pypirc`, `.netrc`, `_netrc`, `.git-credentials`, `.cargo/credentials(.toml)`. Also `$CARGO_HOME/credentials(.toml)`, `$XDG_CONFIG_HOME/gh`, `%APPDATA%\GitHub CLI` on Windows, and the same files in the Windows user folders under WSL.

Removed from the environment: names ending in `_TOKEN`, `_KEY`, `_API_KEY`, `_SECRET`, `_PASSWORD`, `_CREDENTIALS`, `_AUTH`, names containing `SECRET`, plus `SSH_AUTH_SOCK`, `AWS_ACCESS_KEY_ID`, `GOOGLE_APPLICATION_CREDENTIALS`, `DOCKER_AUTH_CONFIG`. Provider keys (`ANTHROPIC_API_KEY`, ...) stay with throng and never reach a job.

## Writes

A job may write its slot's source copy and target dir, `<slot>/scratch`, and temp (`/tmp`, `/var/tmp`, `/dev/shm`, `$TMPDIR`; on Windows `<slot>/scratch/tmp`). Tool caches point into the scratch dir (`XDG_CACHE_HOME` on Linux and macOS, `GOCACHE`, `npm_config_cache`, and on Windows `BLACK_CACHE_DIR` and `PIP_CACHE_DIR`), so a job cannot poison caches other projects use.

The cargo home stays read-only, so a build script cannot change crate sources every other project builds from. Warm-up first runs `cargo fetch` (writes the cargo home, runs no project code), then builds with the cargo home read-only. A `run` command granted the network may write the cargo home.

## Network

Offline jobs (the default) reach loopback only. A job granted the network (warm-up, `network: true` commands) is not limited.

## What each OS enforces

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Writes | Landlock | Seatbelt | low integrity level |
| Secret files | Landlock | Seatbelt | no-read-up labels |
| Secret env vars | removed | removed | removed |
| Offline network | user + net namespace, loopback only; else Landlock TCP port rules | Seatbelt, loopback and Unix sockets only | not isolated (offline env only) |
| Strict reads | Landlock: repo, toolchains, system | Seatbelt: nothing under home but repo and toolchains | not enforced |
| Syscalls (strict) | seccomp denylist | none | none |
| Other processes | user namespace + Landlock: no ptrace, /proc memory or environment reads outside the job; no signals (ABI 6+) | not isolated | low integrity: cannot open throng or your programs |

### Linux

- Landlock (5.13+) limits writes to the job's dirs and hides the secret files. Landlock only grants access, so "everything but the secrets" is built by granting every sibling on the path to each secret. A file created during the job directly in `/`, `/home` or your home is not readable by that job.
- Every job enters its own user namespace, so it cannot read throng's environment (your API keys) or memory through `/proc`. Landlock refuses `/proc/<pid>/mem` and ptrace outside the job, and (ABI 6, Linux 6.12+) signals to processes outside the job and abstract Unix sockets. ABI 9 (Linux 7.1+) also stops connects to Unix sockets outside the job's dirs (Docker, ssh-agent, D-Bus).
- Without user namespaces throng makes itself non-dumpable, so a job of the same user cannot read `/proc/<throng>/environ`. A throng running as root without user namespaces (a root container) cannot stop that; jobs also lose CAP_SYS_PTRACE there.
- Offline network: each job gets its own user and network namespace with only loopback up. A job reaches servers it starts itself on 127.0.0.1, not servers on the host's loopback (a local Postgres): turn the engine's offline mode off for repos whose tests need one.
- Where unprivileged user namespaces are off (Ubuntu 24.04's AppArmor restriction, Docker's default seccomp profile), Landlock (6.7+) refuses TCP connects to ports below 1024 and to 1080, 3128 and 9418 instead. Landlock filters by port, not address, so other ports stay reachable.
- Strict adds a seccomp filter: `ptrace` (except `PTRACE_TRACEME`), `process_vm_readv/writev`, `mount`, `umount2`, `pivot_root`, `kexec_load`, `kexec_file_load`, `bpf`, `init_module`, `finit_module`, `delete_module`, `keyctl`, `add_key`, `request_key`, `perf_event_open`, `open_by_handle_at`, `swapon`, `swapoff`, `reboot`, `acct`, `iopl`, `ioperm` fail with EPERM.
- All of it applies in the child just before exec. A kernel without a feature gets the rest and one warning in the log.
- Jobs run with `no_new_privs`: setuid programs (`sudo`, `ping`) do not gain privileges.

### macOS

- Jobs run under `/usr/bin/sandbox-exec` with a generated Seatbelt profile: default allow, then deny file writes outside the job's dirs (plus `/dev/null`, ttys and the like), deny outbound network except loopback and Unix sockets when offline, deny file contents under your home outside the repo and toolchains (strict), and deny the secret paths last.
- Inside another sandbox `sandbox-exec` fails; throng then runs jobs without it and warns once.
- DNS still resolves through `mDNSResponder` (a Unix socket); connections to the resolved hosts are refused.

### Windows

- Jobs run at low integrity level (a restricted copy of throng's token). Windows refuses a low-integrity process write access to anything of medium integrity: every file, folder and registry key you own by default. The job's slot, target dir and scratch dir get a low label, so the job writes there and nowhere else. `cargo build`, `cargo test` and MSVC `link.exe` work at low integrity.
- Your secret files get a medium label with no-read-up. Your own programs run at medium integrity and are not affected; a low-integrity job cannot read them. Only an engine on throng's default data dir labels your real secrets; engines on another data dir (tests, `--data-dir`) leave them alone, and their jobs can read them.
- Every label is recorded in `<data dir>\sandbox-labels.txt`. `throng sandbox --reset-labels` removes them all and puts each path back to no label.
- Sandboxed jobs run on their own hidden desktop (`throng-jobs-low`). The shared `throng-jobs` desktop of normal jobs is never changed.
- A low-integrity job cannot open throng's process or any of your programs, so it cannot read their memory or environment.
- Shared folders are never labelled low (that would let every low-integrity process write them). Jobs that must write the cargo home (the warm-up `cargo fetch`, commands granted the network) run at normal integrity, with secret variables still removed.
- Not isolated on Windows: network (only the offline environment: dead proxy, `CARGO_NET_OFFLINE`, no-index pip and npm), reads outside the secret paths (strict behaves like standard), secret files created after a job first labelled them, and the jobs' temp dir is `<slot>/scratch/tmp`, not `%TEMP%`.
- Jobs still run in a job object on a hidden desktop.
- A tool that writes into a folder outside the job that already exists, such as a per-user cache folder under `%LOCALAPPDATA%` made by an earlier normal run, gets Access denied there. Python's `tempfile` reads Access denied in an existing folder as a name clash and tries the next name, up to `os.TMP_MAX` (2^31) times, so such a tool hangs until the job's time limit instead of failing. Windows tools find these folders through the known-folder API, which no environment variable redirects, so throng points the caches it knows into the scratch dir: black's (`BLACK_CACHE_DIR`; Django's migration tests run black) and pip's (`PIP_CACHE_DIR`). For another tool, set its cache folder to one inside the repository in your check command. A job that times out says so, and on Windows names this cause; if the command finishes with `THRONG_SANDBOX=off`, this is the likely reason.

## Not covered anywhere

- Claude Code worker lanes (`--provider claude-code`) are separate `claude` processes with their own permissions; only the commands they ask throng's engine to run are sandboxed.
- Reads of files that are not on the secret list (standard level). Use strict.
- DNS lookups on macOS and Linux fallback hosts; data can leave through a resolver.
- Unix sockets outside the job (Docker, ssh-agent) on Linux kernels before 7.1 and on macOS. `SSH_AUTH_SOCK` is removed, but a job that finds the socket can use it.
