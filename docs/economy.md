# throng Economic Node (`throng economy`)

An always-on node, built to run on an OpenWrt router, whose only measure of
success is **realized net earnings**: settled income minus refunds, fees and
attributable costs, read from real payment sources. It finds existing demand
that already has a payment path, checks that buyers and payments exist before
any work, routes the work through authorized workers, and scales or kills
each strategy on what the ledger shows. Generated products, completed tasks
and estimates never count as success.

```
throng economy init [--wallet 0x...] [--identity "Name"] [--postal-address "..."]
throng economy tick [--discover] [--no-discover] [--no-sync] [--json]
throng economy status [--json]
throng economy ledger [--since YYYY-MM-DD] [--json]
throng economy opportunities [--top N] [--json]
throng economy actions [--tail N] [--json]      # every action taken or refused
throng economy jobs [--tail N] [--json]         # jobs and their outcomes
throng economy act '<action JSON>' [--strategy S] [--why TEXT]   # exit 0 ran, 3 forbidden
throng economy propose '<proposal JSON>' [--source S]  # a proposed opportunity into the inbox
throng economy policy '<action JSON>'           # judge only: exit 0 allow, 3 forbid
throng economy stop [--reason TEXT]             # emergency stop: reads only
throng economy resume                           # interactive terminal only
throng economy opt-out <recipient>
throng economy replied <recipient>
throng economy cgi                              # status.json as a CGI response
```

All take `--home DIR` (default `$THRONG_ECONOMY_HOME`, else
`~/.throng/economy`) and `--env-file FILE` (KEY=VALUE secrets, loaded into the
environment and never printed). The router binary `throng-economy` (crate
`throng-economy`) has the same commands.

## One tick

crond runs `tick` every 15 minutes. Each tick runs to completion and exits;
nothing stays resident.

1. **Ledger sync.** Every connector reads its source and appends new entries.
2. **Strategies.** Each strategy's realized net and spend are read from the
   ledger under its tag, and it moves (start, scale, kill) on those numbers only.
3. **Discovery** (every 6 hours): read the sources, validate the top
   candidates, rank.
4. **New strategies** from validated, measurable opportunities (at most 3
   active).
5. **Acting.** Every planned step goes through the policy. Allowed steps run
   at once as jobs for authorized workers; forbidden steps are refused. Both
   go into the actions log. Nothing waits on a person.
6. **Executing** (when `[executor]` is configured): outcomes of jobs running
   on throng's router come back, and queued jobs go out (see
   [The executor](#the-executor)). Each strategy step carries its job's
   outcome, so the next tick sees what really happened.
7. `status.json` and a `journal.log` line are written.

With the emergency stop set (`STOP` in the home), a tick still syncs the
ledger and discovers, and takes no action.

## The ledger

`ledger.jsonl`: one entry per line, append-only, hash-chained (`prev` is the
blake3 of the previous line). Amounts are signed micro-USD (USDC's 6 decimals
map exactly). Kinds: `income` (gross), `refund`, `fee`, `cost`, `inbound`
(money that arrived but is not attributable revenue, such as transfers from
our own wallets; never counted) and `contribution` (seed capital the owner
put in; spendable, never earnings, never net).

    net = settled USD income + refunds + fees + costs

Pending income is shown apart and is not net.

### What the node earned: the epoch

The ledger reads whole accounts, so it also holds money the company had or
earned before and apart from the node. None of that is the node's. Its score
and its spendable balance count only:

* entries at or after `epoch` (top-level in `economy.toml`, RFC 3339; unset:
  the first 0.5.5 tick, kept in `state.json`)
* that its own strategies earned or spent (the entry's strategy tag is one of
  the node's strategies: Stripe metadata `strategy`, `throng_strategy` or
  `channel` set by the node), or that are its own model calls (`model:*`) or
  its own spending (`spend:node`);
* plus owner seed capital (`contribution`, never net).

Everything else (company income and costs, `x402` transfers to the wallet
that no strategy is tagged on, Apify plan costs) is reported as company totals
for context only and never becomes spendable. `status` shows both: "earned by
throng since <epoch>" and "company totals, all time (context only)". Each entry carries its source,
a unique external id (re-reads are deduplicated on source, id and settled
state), the strategy tag it is attributed to, and the evidence to re-read it.

Crash safety: each entry is one write plus `fsync`. On open, a torn last line
is cut off; a broken chain is refused. After every tick the node stores the
ledger length and head hash in `state.json`, and the next tick (and `ledger`)
refuses a ledger whose anchored line changed or that got shorter, so an edit
of the newest line is caught too.

### Sources

| source | how it is read | income | costs |
|---|---|---|---|
| Stripe (one entry per account key) | `GET /v1/balance_transactions` with charge metadata; `GET /v1/account` | charges and payments (gross), refunds, disputes, adjustments | Stripe fees |
| x402 on Base | `eth_getLogs` for USDC `Transfer` to the wallet, then the receipt and block | transfers settled by EIP-3009 `transferWithAuthorization` (the x402 `exact` scheme), from senders not on `own_wallets` | none |
| Apify | `GET /v2/users/me`, `GET /v2/users/me/usage/monthly` | none (no earnings or payout API exists) | plan fee and usage above included credits, per cycle |
| fixed costs | `fixed_costs` in `economy.toml` | none | hosting and subscriptions per month |
| model calls | the node's meter (`model:node`); optionally `throng run` logs | none | each call's cost |

Payouts, transfers and top-ups are our own money moving and are skipped. Non-USD
entries are kept and not counted. Stripe attribution comes from the charge's
metadata `strategy` (or `throng_strategy`, `channel`); x402 income is tagged
`x402`.

All connectors are read-only by construction: the HTTP layer has no general
POST, authenticated GETs go only to allowlisted API hosts, and JSON-RPC is
limited to `eth_blockNumber`, `eth_getLogs`, `eth_getTransactionReceipt`,
`eth_getBlockByNumber` and `eth_chainId`. A Stripe restricted key with read
access to balance transactions and charges is enough.

Public RPCs serve logs for a limited window (publicnode: about 310 days on
Base); older blocks are skipped with a note. Set `x402.rpc_url` to an archive
endpoint to read further back. The cursor is saved per chunk, so a long first
scan resumes on the next tick.

## Discovery

| source | demand signal | payment path | measurable |
|---|---|---|---|
| x402 Bazaar (`api.cdp.coinbase.com/platform/v2/x402/discovery/resources`) | per resource: price, payee, the facilitator's 30-day paid calls and unique payers | x402, USDC on Base | yes: income lands in the wallet the ledger reads |
| Apify Store (`api.apify.com/v2/store`) | paid Actors per category, 30-day users, ratings | Apify Store monetization | no (no earnings API) |
| GitHub bounties (issue search, funded bounty label) | bounty amount, competing claims | bounty platform payout | no; claiming is a PR to someone else's repo |

x402 resources are grouped into categories. Demand is weighted by repeat
buying (calls per payer); one call per payer looks like test or farmed traffic
and counts at 5%. Anything matching trading, betting, prediction markets or
speculative crypto is dropped before ranking, and the `crypto-data` category
(token prices, wallet and DEX data, sold to traders) is rejected.

**Validation** happens before any work, on the chain itself: USDC transfers to
the category's top payee over the last day of blocks, a receipt sample checked
for EIP-3009 settlement, distinct payers, and the resource's live answer
(robots.txt respected). An opportunity is validated only with at least one
x402-settled payment. Evidence (URL, time, blake3 of the bytes, excerpt) is
stored with it in `opportunities.json`.

**Proposals.** Opportunities can also come from outside the connectors:
the router's objective job (a schedule with `propose 1`, whose origin is in
`executor.proposal_origins`) ends its report with ```opportunity blocks, and
`throng economy propose` adds one by hand. They land in `inbox.jsonl`:

```json
{"title": "...", "description": "...",
 "payment": {"rail": "x402", "payee": "0x<an existing seller's payout address>", "resource": "https://<its paid endpoint>", "price_usd": 0.01},
 "buyer_evidence": ["https://..."], "expected_margin": "...", "capabilities_needed": ["public_inbound_endpoint"]}
```

Each tick takes new proposals in and judges them by the node's own rules,
the same as connector-found ones: speculation and crypto-data are rejected;
an x402 proposal that names an incumbent payee and resource is validated
on-chain (payments to that payee, EIP-3009 settlement, the resource's 402
answer); a proposal the node cannot validate (any other rail, or no payee) is
listed with the reason and never becomes a strategy. Nothing in a proposal is
trusted: estimates come from the node's priors and the on-chain volume, not
from the proposer.

**Ranking** is by expected net per dollar and per hour: measurable and
validated first. The estimate uses fixed priors (5% capture of the
repeat-weighted market divided by the square root of the seller count, 6 build
hours, $1 of model spend, success 0.3, 0.4 once validated). These numbers only
order the work. No strategy is ever scored by them.

## Strategies

A strategy is a validated opportunity with a cost budget (default $1: model
calls and any spending under its tag) and a deadline (default 30 days),
tagged in the ledger. Its trial starts when it is created.

* `trial`: budget and deadline run. **Kill** when the budget is spent or the
  deadline passes with realized net <= 0; its unrouted steps are dropped.
* `scaling`: only after realized net > 0 is in the ledger **and** the scale
  gate passes; the budget doubles and the deadline extends.

The scale gate: in `throng economy`, a replayable `throng decide` record
(slug `economy` under the node home) must adopt the strategy over the `hold`
arm (net 0), from one evidence row per completed UTC day of realized net taken
from the ledger (`min_trials` 7); `throng gate --slug economy --decision <id>
--tag scale:<strategy> --root <home>` checks the same record. The router binary
has no decide engine and scales on realized net > 0 alone.

For an x402 category the plan is: build and test the endpoint (a job), expose
it, and list it in the Bazaar at the market's median price. No undercutting,
no free tier.

## Authorization: limits and forbids, no approval queue

Every action is data (`Action`) and is judged in code before anything runs.
There is no human gate: an action is allowed inside pre-authorized limits, or
forbidden. Every decision, allowed or forbidden, is appended to
`actions.jsonl` with the full action, the verdict, the limits it was checked
against and the job it became. The log is hash-chained like the ledger, with
the same torn-tail repair and tail anchor.

**Allowed, inside the limits:**

| action | limit |
|---|---|
| read allowlisted platforms and our own accounts | robots.txt, rate limits, platform terms (`automation_ok`) |
| local work | none (speculation text forbidden) |
| model calls on existing keys | `model_daily_cap_usd` (default $2/day) |
| create accounts, accept platform terms | platforms with `outward = true`; only as `policy.identity` (the company, real identity); no identity configured: forbidden |
| publish listings, set prices | outward platforms; price > 0; commercial rules on the text |
| expose a service | logged |
| submit work (PRs, bounty claims) | outward platforms; commercial rules |
| contact a person | as `policy.identity` only; one recipient per message; each recipient once unless they replied; never after an opt-out (permanent); `messages_per_day` (default 10); email and DMs carry an opt-out line; commercial email carries `policy.postal_address` (CAN-SPAM); commercial rules |
| deliver to a buyer | only when paid |
| spend cash | only from the **spendable balance**; optional `spend_daily_cap_usd` and `spend_per_strategy_cap_usd` (default: none, i.e. the whole balance); no other per-purpose restriction beyond the forbids |
| move money | only to `payout_destinations` (our own accounts and wallet) |

**Spendable balance (bootstrap).** If the node makes money it may spend it;
if it does not, it has no cash.

    spendable = max(0, realized net since the epoch, attributable to the node + seed capital)

Realized net already includes every cost and every past spend (a spend is
written to the ledger as a `spend:node` cost the moment its job is
submitted), so spending and losses draw the balance down. `reinvest_share`
(default 1.0) can hold back part of earnings. Seed capital is
`policy.seed_capital_usd` (default 0), set by the owner in `economy.toml`. The
node records it in the ledger as a `contribution` (raising it later adds the
difference), and it never counts as earnings or net: a strategy that spends
seed money shows a loss until it earns it back.

**Forbidden, always (no limit or setting unlocks these):** trading, betting,
prediction markets, speculative crypto (including the `crypto-data`
category); fake engagement; impersonation (any identity but
`policy.identity`, fake social proof); bulk messages, repeat unsolicited
messages and messages to anyone who opted out; outward actions on platforms
not allowlisted for them; reading a platform whose terms forbid automation, or
a path its robots.txt disallows; moving money to any destination not on
`payout_destinations`; delivery before payment; prices of 0; bespoke contracts
(platform terms go through `accept_terms`); outbound text that offers
discounts, free samples or deliverables, guarantees, refunds, waivers or
pay-later terms, or that discloses sources (repository links, "sourced from",
supplier names).

**Emergency stop.** `throng economy stop` (anyone, any time) writes `STOP`;
from then on everything but reads is forbidden. `throng economy resume` clears
it only on an interactive terminal with `RESUME` typed, so an agent driving
the CLI through pipes cannot restart the node: the stop is Matthew's kill.

The only way an action reaches a worker is a `Cleared` value, which only
`authorize` (the policy) creates. `throng economy act '<json>'` runs one
action through the same path (for workers and operators); `throng economy
policy '<json>'` only judges it.

## The executor

Without it, allowed jobs are only written to `jobs.jsonl`. With it, every
tick sends them to throng-router's control API on the same router and records
what came back:

```toml
[executor]
router_url = "http://127.0.0.1:7788"         # loopback or private addresses only
token_file = "/etc/throng/api_token"          # the control API's bearer token
constraints_files = ["/etc/throng-objective/commercial-rules.md"]
objective_files = ["/etc/throng-objective/goal.txt"]  # given verbatim to every model working for the node
proposal_origins = ["objective"]              # router schedules whose reports may propose opportunities
public_base_url = ""                          # https://<host> of the service gateway behind a tunnel
services_file = "/etc/throng/services.json"   # the gateway's routes
services_owner = "throng"
local_work = "auto"                           # code | research | auto
workspace_dir = "/srv/throng-economy/workspace"   # one git repo per strategy
workspace_owner = "throngw"                   # the worker's user
needs = []                                    # toolchains a worker must have
prepare_outward = true
capabilities = []                             # e.g. "public_inbound_endpoint"
max_dispatch_per_tick = 4
max_running = 4

[executor.effectors]                          # tools that perform side effects
# "send_message:email" = "/usr/libexec/throng/send-email"
```

`crates/economy/openwrt/install.sh` adds the first two lines when
`THRONG_ECONOMY_ROUTER_URL` is set.

A job's life in `jobs.jsonl`: `queued` (the policy cleared it) ->
`dispatched` (a router job id) -> `done` (a result and artifacts under
`artifacts/<job>/`: the router's report, the verified patch, its log) or
`failed` (a machine-readable `code` and the reason). `throng economy jobs`
lists them; `status.json` carries the counts, the latest outcomes and, per
strategy step, its job's outcome.

Before a queued job goes out, the policy judges it again as things stand then
(the stop, limits, the balance, opt-outs); a job it now forbids fails with
`forbidden_at_execution` and the refusal is logged.

| action | what the executor does |
|---|---|
| `local_work` | a router job whose goal is the description, the node's objective (`objective_files`, verbatim) and the standing constraints (the limits it was cleared under, the constraints files, and "no outward action, no spending"). `code`: workers change the strategy's workspace repo and the change is accepted only when throng's engine verified it; the patch is committed to the workspace. `research`: a report written on the router. |
| `expose_service`, `publish_listing`, `set_price`, `submit_work`, `send_message`, `create_account`, `accept_terms`, `deliver`, `spend`, `move_money` | a router research job prepares it (it checks the platform and details, may refine free text) and ends with an `effect` block. The router agent has no credentials and no tool with outward effects. The **policy gate** then checks the effect: it must be the cleared action (same kind, platform, recipients, identity, destination and price; amounts only lower), and the policy must allow it now, judged without counting the job's own reservation twice. Only then does the configured effector (a local executable that gets `{"job","strategy","action"}` on stdin) perform it. Every gate decision is appended to the actions log with `stage: execute`. |
| `expose_service` with `public_base_url` set | built in, no router job: after the gate, a route `/<name>/` on throng-router's service gateway (`services_file`) to a loopback port (an action port below 1024 gets a stable port 20000-29999 for the service to listen on). The outcome is the public URL, where the service must listen, and whether the URL answered. Without `public_base_url`: `missing_capability:public_inbound_endpoint`. |
| reads, model calls | not jobs (`not_executable`): the node makes them itself |

Failure codes: `missing_capability:effector:<kind>[:<platform>]` (no tool
performs it here; nothing was done), `missing_capability:public_inbound_endpoint`
(`expose_service` on a node behind the owner's NAT; the executor never opens
ports or builds tunnels), `forbidden_at_execution`, `effect_mismatch`,
`declined_by_agent`, `no_effect`, `effector_failed`, `router_rejected`,
`router_failed`, `router_cancelled`, `router_lost_job`, `timeout`, `stopped`.
An unreachable router leaves jobs queued for the next tick.

A new workspace repo holds `throng.toml` with one check, `sh ./checks.sh`,
which runs every `tests/*.sh`: throng's engine accepts a change only when that
passes, so a change is as verified as the tests that come with it.

A spend is booked as a cost when its job is queued, so queued spends cannot
add up past the balance. If it never happens (refused, failed, no tool), the
executor books `spend:node` `<job>:released` and the money is spendable again.
A message marks its recipient when queued and stays marked even if sending
fails (no second message to someone who may have got the first).

With the emergency stop set, the executor sends nothing, cancels the jobs
running on the router (`stopped`) and leaves queued jobs queued.

## The coordinator interface

```rust
pub trait Coordinator {
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String>;
    fn state(&self, id: &str) -> Option<JobState>;
    fn schedule_entry(&self, minutes: u32, command: &str) -> String;
}
```

The built-in `FileCoordinator` appends jobs to `jobs.jsonl`; the executor
(or any authorized worker) appends `{"ev":"dispatched"|"done"|"failed","id":..}`
to the same file. A job always carries the action, the limits it was cleared
under and what the node reserved for it.

## Threat model

| threat | control |
|---|---|
| the node (or a model it calls) spends money it does not have | cash spending only from realized net plus owner seed capital; spends hit the ledger at submission; optional daily and per-strategy caps |
| the node trades, bets, impersonates, spams or pays out elsewhere | forbidden in code; no setting unlocks it; executors only take `Cleared` actions |
| outreach becomes spam | one recipient per message, once per recipient unless they reply, permanent opt-outs, daily cap, CAN-SPAM opt-out line and postal address, honest identity |
| something goes wrong | `stop` freezes everything but reads; only a person at a terminal can `resume`; every action is in the hash-chained actions log |
| a secret leaks | keys come from an env file (mode 600); curl reads headers from stdin, so keys never appear in a process list; `Secret` never prints; errors drop query strings |
| SSRF from a discovered URL | https on port 443 only, no credentials in URLs, host resolved and refused if private, loopback, link-local, CGNAT or reserved, then pinned (`--resolve`) so it cannot re-resolve; no redirects |
| scraping against the rules | published APIs only; robots.txt checked for every public page; per-host pacing (1.1 s) and backoff on 429 |
| ledger edits or loss | hash chain, tail anchor in `state.json`, fsync per entry, torn-tail repair, atomic state writes |
| inflated earnings | only settled entries count; own-wallet and non-x402 transfers are `inbound`; payouts and transfers are skipped; non-USD is not counted |
| runaway processes | one tick per crond slot, a lock file (stale after 30 min), no daemon |
| status endpoint exposure | `/cgi-bin/economy` is on uhttpd, LAN only by OpenWrt's default firewall; it serves totals, never secrets |

## Run on OpenWrt

The binary is pure Rust with no TLS stack (HTTPS goes through `curl`), so it
cross-compiles to router targets. For x86-64:

```
cargo build -p throng-economy --release --target x86_64-unknown-linux-musl
scp target/x86_64-unknown-linux-musl/release/throng-economy crates/economy/openwrt/install.sh root@192.168.1.1:/tmp/
ssh root@192.168.1.1 'THRONG_ECONOMY_WALLET=0x... THRONG_ECONOMY_IDENTITY="Your Co" THRONG_ECONOMY_POSTAL="..." sh /tmp/install.sh /tmp/throng-economy /tmp/secrets.env'
```

`install.sh` installs `curl` and `ca-bundle` (apk or opkg), the binary, the
config home `/etc/throng-economy` (mode 700, `secrets.env` mode 600), a crontab
line (`*/15`), a procd boot script that runs one tick at boot and never
respawns, and `/www/cgi-bin/economy`. `uninstall.sh` removes all of it and keeps
the ledger.

`secrets.env` holds the env vars named in `economy.toml` (for example
`STRIPE_SECRET_KEY`, `APIFY_TOKEN`). On the router: `throng-economy --home
/etc/throng-economy actions` shows what it did, `stop` halts it, and
`seed_capital_usd` in `economy.toml` gives it money to start with (default 0).

## Files

| file | content |
|---|---|
| `economy.toml` | connectors, discovery, strategy defaults, policy |
| `ledger.jsonl` | the ledger |
| `actions.jsonl` | every action taken or refused (hash chain) |
| `contacts.json` | recipient history; opt-outs are permanent |
| `STOP` | the emergency stop |
| `jobs.jsonl` | jobs and their outcomes (event log) |
| `artifacts/<job>/` | what a job produced: router report, verified patch, router log, effector output |
| `state.json` | connector cursors, strategies, tick counters, ledger and actions anchors |
| `opportunities.json` | the last ranked discovery pass with evidence |
| `status.json` | what `status` and the CGI endpoint serve |
| `journal.log` | one line per tick |
| `.throng/decide/economy/` | decide spec, arms and evidence for the scale gate (`throng economy` only) |

## Limits

* Apify Store, RapidAPI and Zyla publish no earnings API the node can read, so
  income there is not in the ledger and strategies there are not started.
* The node decides, limits and logs outward work. Building runs on the
  router's workers; an outward side effect happens only through an effector
  configured for it, after the gate. A node with no effectors (the default)
  performs no outward action at all: those jobs fail with
  `missing_capability:...`.
* Income counts for the node only when it is tagged with one of its
  strategies. x402 payments to a wallet the company already uses carry no
  strategy, so they count only once a strategy gets its own attribution
  (Stripe metadata, or its own payTo).
* Validation looks at one day of the top payee's payments; a category with
  several busy sellers is undercounted.
