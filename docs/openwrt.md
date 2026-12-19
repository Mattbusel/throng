# throng on OpenWrt

`throng-router` runs a throng swarm coordinator on an OpenWrt router. The router plans each job with a model, keeps the job queue and the schedule, picks workers, sends them signed tasks, pays for their model calls through its own gateway, and accepts a change only when throng's engine verified it twice: on the worker that wrote it and, with every patch of the job applied together, on a second machine. Workers are ordinary PCs, servers or single-board computers running `throng worker`. They can sit on the router's LAN, behind another NAT, or in another country.

Everything below was measured on emulated hardware (QEMU), not on a physical router. The method and the raw numbers are in [Benchmarks](#benchmarks).

## What runs where

| On the router (`throng-router`) | On each worker (`throng worker`) |
|---|---|
| Planning: one model call splits a goal into independent subtasks (research jobs run entirely here: a tool loop with web search and `fetch_url`) | Clone the repo at the task's revision |
| Persistent job queue (`<state_dir>/jobs/*.json`), restart-safe | Agent task: a verified `throng -p` session on the task's model |
| Cron scheduler for autonomous jobs (UTC) | Check task: apply the job's patches, run the engine's check |
| Worker discovery (mDNS `_throng._tcp`, invites, dial-in links) and ranking: free slots, toolchains, load, RTT, loss, Wi-Fi signal (hostapd over ubus), DHCP/ARP | Sign the result (Ed25519) with the verdict, units, diff and diff hash |
| The verified cost ladder: every subtask starts on the cheapest rung and moves up only when the engine's check rejected the result | No API key: model calls go to a loopback shim that forwards them over the encrypted link |
| Acceptance: signature, task binding, engine verdict, diff hash; then an integration check on another worker | |
| Model gateway: holds the API keys, allows only ladder models and model paths, enforces job, daily and per-node budgets, retries provider rate limits, meters tokens | |
| Federation and relaying with other coordinators | |
| Status and control API, network health sampling | |

The router never builds or runs untrusted code. Its job is orchestration: deciding, dispatching, metering, judging.

## Supported targets

Built in CI (`.github/workflows/openwrt.yml`) with each target's own OpenWrt 25.12.6 toolchain, tested on that CPU under qemu-user, and packaged with the official OpenWrt SDKs: `.apk` for OpenWrt 25.12 (current) and `.ipk` for 24.10.

| Package architecture | Example targets | Rust target | Binary (static, stripped) | gzip |
|---|---|---|---|---|
| `aarch64_cortex-a53` | mediatek/filogic (MT7981/MT7986), qualcommax (IPQ807x), MT7622 | `aarch64-unknown-linux-musl` | 1,904,944 B | 1,111,962 B |
| `aarch64_generic` | armsr/armv8, rockchip | `aarch64-unknown-linux-musl` | 1,904,944 B | 1,111,962 B |
| `arm_cortex-a7_neon-vfpv4` | ipq40xx | `armv7-unknown-linux-musleabihf` | 1,710,912 B | 931,826 B |
| `arm_cortex-a9_vfpv3-d16` | mvebu/cortexa9 | `armv7-unknown-linux-musleabihf` | 1,710,912 B | 931,826 B |
| `mipsel_24kc` | ramips/mt7621 | `mipsel-unknown-linux-musl` (tier 3, nightly `-Zbuild-std`) | 2,100,184 B | 952,979 B |
| `x86_64` | x86/64 | `x86_64-unknown-linux-musl` | 2,429,832 B | 1,221,585 B |

MIPS works. Rust's MIPS targets are tier 3, so CI builds the standard library from source on nightly. Three link details make it run: rustup ships no self-contained crt objects or libunwind for the target, so the link uses the OpenWrt toolchain's `crt*.o` (`-C link-self-contained=no`, `-B` to the toolchain's `lib/`), libgcc_eh stands in for libunwind, and the code is built non-PIC (`-C relocation-model=static`) because the toolchain has no `rcrt1.o` for static PIE. Without the last flag the binary links but crashes on its first instruction. The crate avoids 64-bit atomics, which 32-bit MIPS lacks.

Binary size comes from the `router` cargo profile (opt-level `z`, fat LTO, one codegen unit, `panic = "abort"`, stripped) and from what the coordinator leaves out: no async runtime, no web framework, no tree-sitter, no sandbox. It uses std threads with small stacks, rustls on ring for HTTPS, and pure-Rust Noise (snow) for the swarm.

## Install

### From a package

Download the package for your router's architecture (`opkg print-architecture` on 24.10, `apk --print-arch` on 25.12) from the GitHub Release (every `v*` tag gets all of them, with `SHA256SUMS-openwrt`) or the workflow artifacts, copy it to the router, then:

```sh
# OpenWrt 25.12 (apk)
apk add --allow-untrusted ./throng-router-0.5.5-r1_aarch64_cortex-a53.apk
# OpenWrt 24.10 (opkg)
opkg install ./throng-router_0.5.5-r1_aarch64_cortex-a53.ipk
```

The package installs `/usr/bin/throng-router`, `/etc/init.d/throng`, `/etc/config/throng` (mode 0600, it holds your API key), a ubus ACL that lets the `throng` user read Wi-Fi station stats, and the unprivileged user and group `throng` (uid/gid 377). It depends on `ca-bundle`.

Configure and start:

```sh
uci set throng.main.enabled=1
uci set throng.main.name=home
uci set throng.main.anthropic_key='sk-ant-...'      # or gemini_key + planner_model/ladder below
uci commit throng
/etc/init.d/throng enable
/etc/init.d/throng start
logread -e throng
```

Add a worker. On the router:

```sh
throng-router invite laptop --roles run
```

On the worker (Linux, macOS or Windows, with git and the toolchains your repos need). `throng worker` and `throng remote` are in the node build of throng, not in the release CLI or desktop builds (from 0.6.0): on Linux use `throng-node-<target>.tar.gz` from the release; elsewhere `cargo install throng --locked --no-default-features --features node`.

```sh
throng worker --join thr1.eyJu...     # first run enrolls; later runs reconnect by themselves
```

Submit a job from the router, or from anywhere with an invite that has the submit role:

```sh
throng-router submit --repo https://github.com/you/project.git --goal "Fix the failing date parser test" --needs cargo
throng-router jobs
throng-router patch <job id> > fix.patch

throng remote --join thr1.eyJu...     # an invite made with --roles submit
throng remote submit --repo ... --goal "..."
throng remote job <id>
```

### From source

With the OpenWrt SDK or buildroot and the packages feed's Rust toolchain:

```sh
cp -r openwrt/throng-router <sdk>/package/
cd <sdk>
./scripts/feeds update packages && ./scripts/feeds install rust
make defconfig
make package/throng-router/compile V=s
```

Or cross-build with cargo and package the binary (what CI does; minutes instead of the hour it takes the SDK to build Rust itself):

```sh
# toolchain: openwrt-toolchain-<version>-<target>.tar.zst from downloads.openwrt.org
export CC_aarch64_unknown_linux_musl=<toolchain>/bin/aarch64-openwrt-linux-musl-gcc
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=$CC_aarch64_unknown_linux_musl
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-feature=+crt-static"
cargo build -p throng-router --profile router --target aarch64-unknown-linux-musl
make -C <sdk> package/throng-router/compile THRONG_PREBUILT=$PWD/target/aarch64-unknown-linux-musl/router/throng-router
```

For MIPS add the flags from the workflow's "Cross environment" step.

## Configuration

`/etc/config/throng` (rendered by the init script into `/var/etc/throng/config.json`, mode 0600, owned by `throng`):

| Option | Default | Meaning |
|---|---|---|
| `enabled` | `0` | Start the coordinator |
| `name` | `router` | Name shown to members and peers |
| `listen_port` | `7787` | Swarm port (Noise) on all interfaces; the firewall decides who reaches it |
| `wan_open` | `0` | `1` adds firewall rule `throng_wan` (accept TCP `listen_port` from zone `wan`); `0` removes it |
| `public_addr` | | `host:port` remote nodes dial (put into invites) |
| `api_bind`, `api_port` | `loopback`, `7788` | Control API on `loopback`, `lan` or `all`; bearer token in `<state_dir>/api_token` |
| `service_port` | (off) | Service gateway on `127.0.0.1:<port>` for a public tunnel (see [Service gateway](#service-gateway-and-a-public-endpoint)) |
| `state_dir` | `/etc/throng` | Keys, enrollments, invites, jobs, spend. On small flash use USB storage |
| `anthropic_key`, `gemini_key`, `openai_key` | | Model API keys (never sent to workers) |
| `planner_model` | `anthropic/claude-haiku-5-5` | `anthropic/<model>`, `gemini/<model>` or `openai/<model>` (any OpenAI-compatible chat completions server) |
| `anthropic_base_url`, `openai_base_url`, `gemini_base_url` | the providers' APIs | API bases for a proxy or a compatible local server (llama.cpp, vLLM, LM Studio); `openai_base_url` includes `/v1`. Anthropic's server-side web search is offered only on `api.anthropic.com`; elsewhere research uses `fetch_url` |
| `ladder` (list) | `anthropic/claude-haiku-5-5`, `anthropic/claude-sonnet-5-5` | The verified cost ladder; also the only models workers may call |
| `price` (list) | | `model=in,out` in $ per million tokens for models the built-in table lacks; unknown models are metered at $10/$50 |
| `job_budget_usd`, `daily_budget_usd`, `node_usd_per_day` | `1.0`, `5.0`, `3.0` | Hard spend caps enforced in the gateway |
| `max_attempts`, `max_subtasks`, `max_parallel_jobs`, `task_timeout_s` | `3`, `4`, `2`, `0` | `task_timeout_s`: longest one subtask attempt may run on a worker, seconds; 0: no limit |
| `model_timeout_s` | `0` | longest one model call through the coordinator may take, seconds; 0: no limit |
| `reconnect_grace_s` | `3600` | a worker whose link drops keeps its running tasks: they resume when it reconnects (0.5.11 workers report what they still run; tasks it no longer has go back to the queue at once). Tasks of a worker that does not come back within this many seconds are run again elsewhere; 0: wait forever |
| `model_slots` | `0` | model calls the model server runs at once (llama-server `-np`). While worker sessions fill them, the coordinator's research waits for a free one and a research schedule skips its run while builds wait for workers; 0: off |
| `model_call_tries`, `job_retries`, `retry_base_s`, `retry_max_s` | `4`, `4`, `60`, `1800` | Transient failures (network unreachable, DNS, connection refused, timeouts, 429, 5xx, a model server still loading): attempts per model call with backoff 2, 4, 8 s (at most 60 s); a job whose planning or research still failed that way is queued again after `retry_base_s` doubling up to `retry_max_s`, at most `job_retries` times (its log says which attempt). Budgets, cancellations, refusals and 4xx are never retried |
| `x402_pay_to`, `x402_network`, `x402_facilitator`, `cdp_key_id`, `cdp_key_secret`, `public_url`, `service_name` | (off), `base`, Coinbase CDP | x402 payments on the service gateway (see below) |
| `mdns` | `1` | Announce `_throng._tcp` on the LAN address |
| `fetch`, `web_search`, `fetch_allow_private`, `fetch_allow_host` (list) | `1`, `1`, `0` | Research tools and the SSRF guard |
| `jail`, `memory_limit_mb`, `nice` | `1`, `128`, `10` | Isolation (see below) |

Peers (`config peer`) and schedules (`config schedule`) are sections; see the commented examples in the installed file. A schedule with `option propose '1'` gets a request appended to its goal to report proposed opportunities in ```opportunity blocks, which the Economic Node takes into its inbox (docs/economy.md). A schedule:

```
config schedule 'nightly'
	option cron '0 3 * * *'
	option kind 'code'
	option repo 'https://github.com/you/project.git'
	option goal 'Find and fix one failing test'
	option budget_usd '0.5'
	list needs 'cargo'
```

## Security model

The coordinator can be reachable from the internet. Its security comes from authentication, authorization, encryption, metering and isolation, not from hiding.

**Threats considered:** a stranger on the internet or the LAN connecting to the swarm port; a passive or active network attacker between nodes; a stolen or leaked invite; a compromised or buggy worker returning a bad or forged result or trying to spend the owner's model budget; a compromised peer coordinator; an agent-driven fetch aimed at the router's own admin interfaces or the LAN; the coordinator competing with routing for CPU and memory.

**Transport.** Every link is Noise XX (`Noise_XX_25519_ChaChaPoly_BLAKE2s`) with a static X25519 key per node, so both ends are authenticated and traffic is encrypted. A joining node pins the coordinator's key from its invite; a peer pins its peer's key. Transport nonces are implicit and strictly sequential, so a replayed, reordered or altered frame fails to decrypt and drops the link; a recorded session replayed on a new connection fails at the handshake because each handshake mixes in fresh ephemeral keys.

**Enrollment.** `throng-router invite NAME --roles ...` makes a single-use secret (24 random bytes, stored hashed, with an expiry). A node redeems it inside the Noise session; the coordinator records the node's Noise and Ed25519 keys and signs an enrollment record naming them and its roles. A used, expired or unknown invite is refused, and a revoked key cannot enroll again.

**Authorization.** Roles: `run` (execute tasks), `submit` (submit jobs and read its own jobs), `federate` (a peer coordinator lending workers), `relay` (be reachable through this coordinator), `admin` (enroll, revoke, read everything over the link). Every message is checked against the sender's roles on every receipt, so a revocation takes effect immediately for new messages and drops the live link within 5 seconds. Rate limits: handshakes per source address per minute, job submissions per node per hour, a cap on simultaneous links.

**Signed work.** Tasks are signed by the coordinator and name the node they are for; results are signed by the worker and carry the hash of the exact task body they answer. The coordinator ignores a result signed by any other key, for another task body, for a task not assigned to that node, or after the task finished. Through a peer coordinator, the worker's own signed result travels inside the peer's, and both must agree.

**Acceptance.** A subtask is accepted only with the engine's passing verdict, a non-empty diff whose blake3 hash matches the signed hash, and (through a peer) a matching inner result. The job completes only when all accepted patches, applied together on a different worker where one is available, pass the engine's check again.

**Keys and money.** Model API keys stay on the coordinator (`/etc/config/throng` 0600 root, copied to tmpfs 0600 for the service). Workers get a per-task token that only their loopback shim accepts. The gateway forwards only model-generation paths, only for a task running on the calling node, only for models on the ladder, and only while the job, the day and the node are under budget. Spend is metered from the provider's own token counts.

**Outbound fetches.** `fetch_url` resolves the host, refuses loopback, RFC 1918, link-local, CGNAT, multicast, unspecified, unique-local, NAT64 and every address the router itself holds (its WAN address reaches LuCI too), then connects to the address it checked, so DNS rebinding cannot swap it. Redirects are re-checked. Size and time are capped, and so is the number of fetches per job. `fetch_allow_private` and `fetch_allow_host` open this up on purpose.

**What the owner opts into.** With `wan_open=1` the swarm port accepts TCP from the internet: anyone can attempt a Noise handshake; only enrolled keys get further. The control API is HTTP with a bearer token and is bound to loopback by default; do not expose it to the WAN (use `throng remote` with a submit or admin invite instead). An enrolled worker sees the repos and prompts of the tasks it runs and can spend up to its daily quota; give `run` only to machines you control. A peer you federate with sees the tasks you lend to it.

**Isolation from the router.** The service runs as the unprivileged user `throng` under procd, in a ujail (when installed, as on stock 25.12) that mounts only its state directory read-write and the few files it reads, with an address-space limit (`memory_limit_mb`), `nice 10`, no core dumps and a file-descriptor limit. It never touches network configuration; the only firewall change is the opt-in `throng_wan` rule. It runs no untrusted code: builds and tests run on workers, inside throng's own sandbox there.

## Service gateway and a public endpoint

`option service_port '8443'` starts the service gateway on `127.0.0.1:8443`
(loopback only). It forwards `https://<public host>/<service>/<rest>` to
`127.0.0.1:<port>/<rest>` for the routes in `<state_dir>/services.json`, which
only the Economic Node's executor writes (after its policy cleared an
`expose_service`). `GET /_health` answers `ok`. A route can never point at the
swarm port, the control API or the gateway itself, backends are loopback
only, and names are lowercase path segments.

To publish it without opening any port on the owner's network, run an
outbound tunnel client on the router that points at that one port:

```sh
apk add tailscale            # tailscaled runs under procd
tailscale up --hostname=<name>          # log in once with the printed URL
tailscale funnel --bg --https=443 http://127.0.0.1:8443
# -> https://<name>.<tailnet>.ts.net/<service>/...
```

(Cloudflare Tunnel works the same way: `cloudflared tunnel run` with an
ingress rule to `http://127.0.0.1:8443` and a catch-all 404.) Then set
`public_base_url` in the Economic Node's `[executor]`.

### x402 payments on the gateway

With `option x402_pay_to '0x...'` every call to a route must be paid, in USDC
on `x402_network` (`base` or `base-sepolia`), at the route's `price_usd`
(written by the Economic Node after its policy cleared a listing or a
price), using x402 version 2:

* no `PAYMENT-SIGNATURE`: `402` with the terms (`exact` scheme, `payTo` the
  configured wallet, the route's price in atomic units) in the body and the
  `PAYMENT-REQUIRED` header; nothing reaches the service;
* a payment for other terms (another amount, wallet, asset or network) is
  refused before the facilitator sees it;
* the facilitator (`x402_facilitator`; Coinbase's CDP facilitator needs
  `cdp_key_id`/`cdp_key_secret`, an Ed25519 CDP key, and signs each call
  with a two-minute JWT; `https://x402.org/facilitator` takes Base Sepolia
  without a key) verifies it; only then is the request forwarded (without
  the payment header);
* an answer with status 400 or above is passed back unsettled (a failed call
  costs nothing); otherwise the payment is settled and only then is the
  answer released, with the receipt in `PAYMENT-RESPONSE`. A settlement the
  facilitator refuses or cannot complete withholds the answer;
* each settlement is appended to `<state_dir>/settlements.jsonl` (time, tx
  hash, network, payer, pay-to, amount, route, strategy, resource).

A route without a price, or with a zero price, answers `503` and is never
served free. `GET /.well-known/x402` and `GET /openapi.json` (with
`x-payment-info` per route) describe the priced routes at `public_url` (or
the request's host), for x402 discovery directories.

`/_optout?r=<recipient>&t=<token>` records a one-click email opt-out in
`<state_dir>/optouts.jsonl`; the token is a keyed hash with
`<state_dir>/optout.key`, which the gateway creates and the Economic Node
reads to sign the links in its emails.

What the internet can reach: only the gateway's routes, its discovery
documents and the opt-out link. The control API, SSH,
LuCI and ubus stay on loopback/LAN and are not behind the tunnel; the tunnel
is outbound, so no firewall rule or port forward is added (`wan_open` stays
0). When the router itself is a VM behind QEMU user-mode NAT (as in the
emulated setups here), nothing on the host's LAN becomes reachable either.

## NAT, federation, relays, WireGuard

Members always dial out, so a worker or a peer coordinator behind NAT needs no port forward: it keeps one TCP link open (pings every 5 s both ways) and the coordinator pushes tasks down it. Only the coordinator that others dial needs a reachable port (`wan_open=1`, `public_addr`).

Federation: on coordinator B, add a `config peer` for A with `lend 1` and an invite from A made with `--roles federate`. B dials A and offers its workers' free slots; A sends B tasks like it sends any worker; B runs them on its own workers, routes their model calls up to A (A pays for its own jobs), and returns each result signed by the worker and countersigned by B.

Relay: a coordinator with no reachable address at all adds a peer with `relay 1` (an invite with `--roles relay`); its nodes then dial the relay with `throng worker --relay host:port`. The relay splices bytes and sees only ciphertext: the Noise session is end to end with the coordinator, whose key the node pins.

WireGuard: if you already run WireGuard between sites, point `public_addr` and invites at the tunnel addresses and leave `wan_open=0`. Noise still authenticates every node, so the overlay is defense in depth, not a requirement.

## Benchmarks

All numbers come from emulated routers: QEMU in WSL2 on an x86_64 PC, not real hardware. Absolute throughput under emulation says nothing about a real router's NIC or switch; compare the conditions with each other, not with a spec sheet.

**Setup** (scripts kept outside the repo). OpenWrt 25.12.6 official images:

- Router A: armsr/armv8, `-cpu cortex-a53 -smp 2 -m 256`, TCG. LAN on a bridge with two workers (Linux network namespaces), WAN on an "internet" bridge (203.0.113.0/24) NATed to the real internet.
- Router B: x86/64, KVM, 256 MB, behind its own WAN address with its own LAN and one worker.
- Router M: malta/le (mipsel 24Kc), TCG, 256 MB.

The packages came from the CI workflow and were installed with `apk add`. Model: Google Gemini on a free-tier key (no Anthropic key was available for the test). Planner `gemini-3.5-flash-lite`; ladder `gemini-3.5-flash-lite`, `gemini-3.1-flash-lite`, `gemini-3.5-flash`.

### Footprint (router A, aarch64, ujail, user `throng`)

| Measure | Value |
|---|---|
| Binary | 1,904,944 B (1.1 MB gzipped); package 1867 KiB installed |
| RSS just after start, 2 workers linked | 1,560 kB, 9 threads |
| RSS idle after the job runs | 2,060 kB, 10 threads; VmSize 4,472 kB |
| Peak RSS (VmHWM) over about 21 min that included a full job run (planning, dispatch, about 180 gateway model calls over TLS, a peer link) | 2,356 kB |
| CPU over the same 1,254 s | 9.38 s, an average of 0.75% of one emulated core |
| Router M (mipsel), coordinator plus one remote worker | RSS 2,144 kB, 8 threads |

### Forwarding while the coordinator works

LAN worker namespace to a server on the WAN bridge, through router A's NAT: iperf3, three 10 s runs per condition. TCP is a bulk stream (GSO keeps it fast even under emulation); UDP uses 1400-byte datagrams offered at 3 Gbit/s, which loads the emulated CPU per packet.

| Condition | TCP mean (Mbit/s) | UDP 1400 B delivered, mean (Mbit/s) |
|---|---|---|
| Before installing throng | 5,949 | 1,893 |
| Coordinator running, idle, workers linked | 6,006 | 2,021 |
| During a job (planning, dispatch, gateway traffic; workers building on the same PC) | 5,716 | 1,477 (runs 1,256 / 1,653 / 1,522) |
| Coordinator told to stop, 4 busy host cores (control) | | 1,993 |

TCP forwarding did not change measurably. UDP small-packet forwarding was 25% lower in the run taken during a job, with a wide spread between runs. That run had the workers compiling and testing on the same PC that emulates the router, and the coordinator's own CPU use over that period averaged 0.75%, so this setup cannot attribute the drop to the coordinator. A synthetic 4-core host load did not reproduce it. The "stopped" control may have overlapped the coordinator's shutdown. Measure on real hardware, with workers on separate machines, before relying on any number here. Ping through the router stayed between 0.5 and 3 ms in all conditions.

### End-to-end runs

- **Planning on the router works.** Every code job was split into two subtasks touching different files, in 1-2 s (TLS to the model API from the emulated aarch64 router). Dispatch to the two LAN workers happened in the same second.
- **Verified acceptance works.** In run `je5fa17cc2568`, subtask 1 ("Add median to src/stats.rs") was accepted from worker wA1 on `gemini-3.5-flash-lite`: `PASS test, 3 passed, 0 failed`, test and secrets gates passed, 31 changed lines, signed by the worker's key. The router rejected the other subtask's results when the engine's check failed, and moved them up the ladder.
- **Federation works across NAT.** Router B dialed out to router A's public endpoint (opened by the `throng_wan` rule), enrolled with a federate invite and lent its worker. A sent subtasks to B, B ran them on its LAN worker, routed the worker's model calls up to A (A metered them against its own job), and returned the results signed by the worker inside B's signature (`n1oPvHXe... via CVM/Pv5X...`). A judged them like any other result.
- **The gateway's budget and rate-limit handling works.** 429 responses were retried after the provider's own `retryDelay`. Daily quotas were not retried. When the daily cap was reached, calls got HTTP 402 and the job stopped instead of overspending.
- **Remote worker behind NAT, on MIPS.** A worker on router B's LAN joined router M (the mipsel coordinator) at its public address and stayed linked (RTT 7 ms).
- **No code job completed.** Across four runs, the free-tier Gemini models wrote changes that the engine's check rejected (including "stopped: max steps"), or their calls hit daily request quotas, before both subtasks of one job were accepted. So the integration-check step was exercised only in the socket-level tests (`ladder_forgery_and_acceptance`), not end to end. A run with a paid key on a stronger ladder (the default, `claude-haiku-5-5` then `claude-sonnet-5-5`) is the open item.

Model spend metered by router A at list prices over all runs: $1.85 (628 calls), against a Gemini key on the free tier.

### Security checks against the live router (from the internet side)

| Attempt | Result |
|---|---|
| Never-enrolled key says hello | `denied: not enrolled`; router logs `refused unknown or revoked key` |
| Node pins the wrong coordinator key (impostor or MITM) | Handshake aborted: `remote key does not match the pinned coordinator key` |
| Run-only node asks for job data / submits a job | `role submit or admin required` / `role submit required` |
| Reused invite | `join refused: invite already used` |
| A recorded 496-byte client session replayed on a new connection | Router: `noise: decrypt error`; nothing answered |
| Control API without a token / with a wrong token (LAN) | 401 / 401 |
| Control API from the WAN | Unreachable (the WAN rule opens only the swarm port) |
| `fetch_url` to `192.168.1.1/cgi-bin/luci`, the router's WAN address, `127.0.0.1`, `[::1]`, `localhost`, `169.254.169.254` | Refused (own address / link-local); `https://example.com/` fetched (HTTP 200) |

## Tests

- Unit and socket-level tests (`cargo test -p throng-swarmnet -p throng-router`): handshake, pinned-key mismatch, replay of a recorded session, signature tampering and wrong signers, single-use invites, revocation, rate limits, the SSRF guard, cron, plan parsing, token metering, Gemini gateway paths, and over real sockets: unknown keys, forged invites, wrong scopes, revoked nodes dropped, forged and misdirected results ignored, the gateway refusing other nodes' tasks, models off the ladder and non-model paths, the ladder climbing after a rejection, the integration check, and a relay reaching a coordinator with no reachable address. CI runs them on aarch64, armv7, mipsel and x86_64 under qemu-user.
- End to end in emulated OpenWrt: see [Benchmarks](#benchmarks).
