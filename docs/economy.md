# throng Economic Node (`throng economy`)

An always-on node, built to run on an OpenWrt router, whose only measure of
success is **realized net earnings**: settled income minus refunds, fees and
attributable costs, read from real payment sources. It finds existing demand
that already has a payment path, checks that buyers and payments exist before
any work, routes the work through authorized workers, and scales or kills
each strategy on what the ledger shows. Generated products, completed tasks
and estimates never count as success.

`throng economy` is in the node build of throng
(`cargo install throng --locked --no-default-features --features node`;
`throng-node-<target>.tar.gz` on Linux releases from 0.6.0), not in the
release CLI or desktop builds. The standalone `throng-economy` binary is the
same node without the `throng decide` scale gate.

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
3. **Discovery** (every 6 hours): read the sources, rank by market heat,
   validate the top candidates (hottest first) and measure their on-chain
   demand, rank again.
4. **New strategies** from validated, measurable opportunities, in ranking
   order: by default the hottest validated markets first (at most
   `max_active` active).
5. **Acting.** Strategies are ordered: realized net first (positive, zero,
   negative), hotter markets first among comparable results. Every planned
   step goes through the policy. Allowed steps run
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

**Proposals without an incumbent.** A proposal often names a market but not
a payee it can be checked against (`"payee": "0x... (confirm on x402scan)"`).
Each discovery pass keeps the paid Bazaar resources it read in `market.json`;
an x402 proposal without a checkable payee takes its incumbent from there:
the top resource on the proposal's own host when the Bazaar lists that host,
else the top resource of its category (resources sharing most of the
proposal's words first, then by paid volume; one paid in the last 7 days
when there is one). Uncategorized proposals need at least two shared words.
The proposal is then validated on-chain like any other; one with no matching
market keeps its reason and never becomes a strategy. Other rails and other
rejections (speculation, crypto-data) are left as they are.

**Ranking** (`[discovery.ranking]`, owner policy). By default (`mode =
"demand"`) the most competitive markets with the most buyers spending money
now come first. The order is: not rejected and measurable first, then
**market heat**, then expected net per dollar and per hour. Validation is not
a sort key but a gate: nothing opens without real payments, and the node
validates in heat order, hottest first.

Market heat is measured demand only, never an estimate and never earnings:

| metric | source | term (default weight) |
|---|---|---|
| distinct buyers, last 7 days | USDC transfers on Base to the market's top 5 payees (by paid volume) | 2.0 x ln(1 + buyers) |
| spend volume, last 7 days | same transfers, USD | 1.0 x ln(1 + USD) |
| momentum | the same window: newer half over older half (clamped 1/4 to 4) | 1.0 x ln(momentum) |
| buyers, last 30 days | Bazaar unique payers over the market's resources | 1.0 x ln(1 + buyers) |
| spend volume, last 30 days | Bazaar paid calls x price | 0.5 x ln(1 + USD) |
| sellers paid in the last 7 days | Bazaar `lastCalledAt` | 0.25 x ln(1 + sellers) |

Recency: 30-day figures of resources not paid in the last 7 days count at
`stale_weight` (0.25). Bazaar counts are weighted by repeat buying as above.
Competition never lowers heat: more sellers with paying buyers is proof of a
hot market, and the seller weight is never negative. The on-chain window is
read once a day per validated market (`onchain_days`, newest blocks first,
ranges the RPC refuses halved, at most `onchain_max_calls` calls per market;
`coverage` says how much was read, and momentum uses only payees read
completely). Our own payout wallet is never one of the payees.

```toml
[discovery.ranking]
mode = "demand"          # or "expected_net": the 0.5.9 order
w_buyers_7d = 2.0
w_volume_7d = 1.0
w_momentum = 1.0
w_buyers_30d = 1.0
w_volume_30d = 0.5
w_sellers = 0.25         # never below 0
stale_weight = 0.25
onchain_days = 7.0
onchain_payees = 5
onchain_max_calls = 200
scale_bonus = 1.0
```

In `demand` mode a validated opportunity opens a strategy when its heat is
above zero; in `expected_net` mode when its expected net is positive (as in
0.5.9). Expected net uses fixed priors (5% capture of the repeat-weighted
market divided by the square root of the seller count, 6 build hours, $1 of
model spend, success 0.3, 0.4 once validated). Heat and these estimates only
order the work and size rewards. No strategy is ever scored by them: the
ledger is the only measure of success.

**Rewards for hot markets.** Among strategies with comparable realized
results (same sign of realized net), the hotter market's jobs go out first:
the executor sends queued jobs in that order and gives the router a job
priority from it (the router starts jobs and hands out free worker slots by
priority, then age; scheduled jobs keep priority 0). When the ledger shows
realized net > 0 and the scale gate passes, the budget grows by
2 x (1 + `scale_bonus` x the strategy's heat percentile among the open
strategies): x2 for the coldest, x4 for the hottest with the default bonus.
Heat sizes the reward; it never triggers a scale-up and never counts as
earnings.

`throng economy opportunities` lists heat and its metrics (buyers and volume
over 7 and 30 days, momentum, sellers paid in 7 days / all, validated,
expected net); `status.json` carries them under `opportunities_top[].heat`.

## Strategies

A strategy is a validated opportunity with a cost budget (default $1: model
calls and any spending under its tag) and a deadline (default 30 days),
tagged in the ledger. Its trial starts when it is created.

* `trial`: budget and deadline run. **Kill** when the budget is spent or the
  deadline passes with realized net <= 0; its unrouted steps are dropped.
* `scaling`: only after realized net > 0 is in the ledger **and** the scale
  gate passes; the budget doubles (up to x4 in the hottest markets, see
  Ranking) and the deadline extends.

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
the CLI through pipes cannot restart the node: the stop is the owner's kill.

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

optouts_file = "/etc/throng/optouts.jsonl"    # the gateway's one-click opt-outs

[executor.effectors]                          # tools that perform side effects
"send_message:email" = "builtin:email"        # or a local executable
"publish_listing:x402" = "builtin:x402-listing"
"set_price:x402" = "builtin:x402-price"

[executor.email]                              # builtin:email (Resend)
from = "Your Co <hello@mail.example.com>"     # name = policy.identity
from_domains = ["mail.example.com"]           # verified with the provider
api_key_env = "RESEND_API_KEY"
optout_key_file = "/etc/throng/optout.key"    # shared with the gateway

[executor.listing]                            # builtin:x402-listing
directories = ["x402scan"]
# key_file = "<home>/listing.key"             # created on first use

[executor.retry]                              # transient failures
max_attempts = 4
base_minutes = 15
max_minutes = 240
window_hours = 72

[executor.runner]                             # verified services behind the gateway
enabled = false
dir = "/srv/throng-services"
memory_mb = 128
cpu_percent = 50
pids_max = 64
```

and, to attribute gateway income, `settlements_file = "/etc/throng/settlements.jsonl"`
under `[x402]`.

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

### Built-in effectors

| key | value | what it does |
|---|---|---|
| `send_message:email` | `builtin:email` | one plain-text email through Resend from `email.from` (its domain must be on `email.from_domains`, its name the identity the message was cleared as), with an idempotency key (a repeated job cannot send twice), the policy's opt-out line and postal address, and a one-click opt-out link plus `List-Unsubscribe` headers pointing at the gateway's `/_optout`. The link carries a keyed token, so it opts out only its own recipient; the next tick applies it permanently. An opted-out recipient or more than one recipient is refused by the tool too. |
| `publish_listing:x402` | `builtin:x402-listing` | sets the cleared price (above zero) and the listing's title and text on every gateway route the listing's strategy exposed, then registers `public_base_url` with x402scan (`register-origin`): the Sign-In-With-X challenge is signed (EIP-191) by the node's listing key, a secp256k1 key created in the home on first use that holds no funds and is never the payout wallet's key (`throng economy listing-key` prints its address). A directory that asks for a payment instead of a sign-in is never paid. |
| `set_price:x402` | `builtin:x402-price` | the cleared price on one route the job's strategy exposed. |

`create_account`, `accept_terms`, `deliver`, `spend`, `move_money` and
`submit_work` have no built-in tool. On x402, delivery is the gateway
serving a paid request.

### x402 on the gateway, and whose income it is

throng-router's gateway (docs/openwrt.md) can require payment on every
route: an unpaid call gets `402` with the route's price in USDC to the owner's
wallet; a paid call is verified by the facilitator, forwarded, and its answer
released only after the payment settled. A route with no price is not served.
Each settlement goes into `settlements.jsonl` with the route's strategy. When
the ledger reads that payment on chain (same tx hash and amount, to the
wallet), the income is tagged with the strategy, so it counts as the node's
own earnings. The chain stays the only source of income.

### Retries

A job that failed for a transient reason goes back to the queue: `router_failed`
with a reason such as network unreachable, DNS, connection refused, a timeout,
429 or 5xx, or a model server still loading; `router_lost_job`; and
`effector_failed` for listings and prices. It waits `base_minutes * 2^(n-1)`
(at most `max_minutes`) after the failure, at most `max_attempts` times, and
only for failures newer than `window_hours`. Each retry is a `retry` event in
`jobs.jsonl`; the job's outcome shows `retries`. Never retried: policy
refusals, missing capabilities, effect mismatches, declined or empty effects,
verification failures, timeouts, spends, transfers, and a message whose
sending tool ran. Nothing is retried under the emergency stop or for a killed
strategy, and the policy judges every retried job again before it goes out.
The router itself retries model calls and requeues jobs whose planning
failed transiently (docs/openwrt.md), so a job reaches the node as failed
only after those retries.

### The service runner

With `runner.enabled`, each tick looks at every gateway route a strategy
exposed. When that strategy's workspace has a committed `serve.sh` (the
workspace only takes engine-verified patches):

1. the policy judges `expose_service` for the route again (the emergency stop
   stops every service);
2. the commit is exported to `<dir>/<route>/<commit>` and its `checks.sh` runs
   there as the service's own user; a revision whose check fails never starts
   and is not checked again;
3. procd runs it as `throng-svc-<route>`: `throng-economy service-exec` puts
   itself in a cgroup (`memory.max`, `cpu.max`, `pids.max`), then runs
   `sh ./serve.sh` as `svc-<route>` (its own uid, no shell, no supplementary
   groups, a clean environment with `PORT`, `HOST=127.0.0.1`, `BIND`,
   `DATA_DIR`); procd restarts it when it crashes and its output goes to the
   system log;
4. every tick, a service whose user listens anywhere but `127.0.0.1:<port>`
   is stopped, and that revision stays stopped.

A new commit replaces the running revision. Starts, updates and stops are in
the actions log with `stage: service`; `throng economy services` lists them.
Without cgroup v2 the runner refuses to start anything.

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

## Capabilities: the toolbox, capability development, the broker, owner actions (0.5.7)

The node's initial tools are not its ceiling. This section is the infrastructure it uses to get more; what it builds or uses is its own choice.

### The toolbox

`crates/economy/openwrt/toolbox/install.sh` (OpenWrt 25.12, x86_64 or aarch64, a few GB of disk) installs podman and builds `localhost/throng-toolbox`: Debian 13 with Python 3 (pip, uv), Node.js (npm), Rust (cargo), git, build tools, SQLite, PostgreSQL, Redis, headless Chromium with Playwright (Python and Node), `osv-scanner`, `pip-licenses`, and `throng-browse` (one JSON request on stdin: `url`, optional `steps` of `goto`/`fill`/`click`/`check`/`select`/`press`/`wait_for`/`wait_ms`/`wait_url`/`extract`/`screenshot`; one JSON result). Inside, the user `w` (uid 1000) may install packages: `sudo apt-get update && sudo apt-get install -y <pkg>`, `pip install --user`, a `uv venv`, `npm install`, `cargo install`. That changes only the container.

Isolation, enforced by the host and not by the code inside: one fixed user namespace for every container (`--uidmap 0:200000:65536`: container root is host id 200000, never host root), the `throng` network (bridge `thr0`, 10.89.0.0/24) as fw4 zone `ctr` that forwards only to the WAN and refuses 10/8, 172.16/12, 192.168/16, 100.64/10 (Tailscale), 169.254/16, 127/8 and multicast, and accepts input only on the swarm port (7787) and the broker (10.89.0.1:7790); memory, CPU and process limits; only the mounts named by the caller (never the node's home, `/etc/throng-broker`, `/etc/config` or a binary path writable).

```toml
[executor.toolbox]
enabled = true
image = "localhost/throng-toolbox:latest"
broker_url = "http://10.89.0.1:7790"                     # how containers reach the broker
broker_token_file = "/etc/throng-broker/agent.token"     # mounted read-only as /run/throng/broker-token

[executor.runner]
container = true      # services and their checks run in the toolbox, published on 127.0.0.1:<port> only
memory_mb = 512
```

Services see `PORT`, `HOST=0.0.0.0` (inside the container), `DATA_DIR=/data`; the revision is mounted read-only at `/srv/app` (build into `/data`). The procd services the installer adds: `throng-broker` (root), `throng-browser` (the router's browse tool on 127.0.0.1:7791; UCI `option browser_url 'http://127.0.0.1:7791'`), `throng-toolbox-worker` (`throng worker` in the toolbox with the workspaces and `/capabilities` read-only).

### The capability library and the development loop

```toml
[executor.library]
enabled = true
library_dir = "/srv/throng-capabilities/library"   # git; tags <name>/v<N>; active.json
auto_develop = true          # missing_capability:effector:* opens a develop_capability job
max_develop_per_day = 3
develop_budget_usd = 1.0
vuln_fail_at = "HIGH"        # OSV severity that blocks promotion
# licenses_ok / licenses_blocked: SPDX ids; unknown licenses are refused
```

1. **Trigger.** The node acts `{"action":"develop_capability","name":"<name>","purpose":"...","provides":["effector:<kind>[:<platform>]" | "tool:<name>"]}` itself, or the executor opens one when a job fails with `missing_capability:effector:<key>` (one per key, capped per day). Kinds reserved to the owner (`spend`, `move_money`, `sign_contract`) and a missing public endpoint file an owner request instead.
2. **Build.** A code job on the workspace `cap-<name>` (its `checks.sh` runs the manifest's `setup` and `tests`), sent to workers that have git, python3, node and cargo (the toolbox worker). The goal tells the agents to research existing solutions first (web, browser, the library) and what to deliver: `capability.toml`, code, tests, lockfiles. The engine accepts only a change whose check passed.
3. **Verify.** The accepted revision is exported and checked in a fresh toolbox container by `capcheck` (root owned, mounted read-only): manifest fields, exact dependency pins and lockfiles (their hashes go into `PROVENANCE.json`), `setup` from the lockfiles, `tests`, licenses of what was installed, known vulnerabilities in the lockfiles (OSV).
4. **Promote.** The capability is copied into the library, committed, tagged `<name>/v<N>`, and `active.json` points to it. Older versions stay.
5. **Use.** Job goals list the relevant active capabilities with version and commit; workers read them under `/capabilities`. An active capability that provides `effector:<kind>[:<platform>]` performs that action after the policy gate cleared it, in a toolbox container with only its own data directory, the library read-only and the broker; it gets `{"job","strategy","action","plan"}` on stdin and prints one JSON line.
6. **Measure and roll back.** Each use is a record in `capability-uses.jsonl` (version, job, strategy, ok). `throng economy capabilities` shows per version: uses, failures, failure rate, and the ledger net of the strategies that used it. When both the active version and the one before it have `rollback_min_uses` uses and the active one fails `rollback_margin` more often, the tick rolls it back; `throng economy capability-rollback <name> [--to N]` does it by hand.

**What self-developed code can never change.** It runs as an unprivileged user in a container that has none of these mounted: the policy and `economy.toml`, the ledger and its connectors' keys, the actions log, the owner-actions queue, the stop file, financial limits and payout destinations, the broker's secrets and config, host, router, firewall and tunnel config, and the throng binaries (all root owned on the host). Its effectors are reachable only through the policy gate, which judges the action, not the plugin.

### The credential broker

`throng economy broker serve --dir /etc/throng-broker` (procd, root). `/etc/throng-broker/secrets.env` (0600) holds `GITHUB_TOKEN`, `VERCEL_TOKEN`, `GMAIL_CLIENT_ID`, `GMAIL_CLIENT_SECRET`, `GMAIL_REFRESH_TOKEN`; `broker.toml` the listen addresses, `vercel_team`, `gmail_from`, `log_file`, `economy_home`. Clients: `throng economy broker add-client <name> --scopes github,git,vercel,gmail.read,gmail.send,vault --out <token file>`; the installer makes `executor` (all scopes; `/etc/throng-economy/broker.token`) and `agent` (all but `gmail.send`; mounted into containers). Requests carry `Authorization: Bearer <token>` and `X-Throng-Job`:

| endpoint | body |
|---|---|
| `POST /v1/github` | `{method, path, body}` (REST) |
| `POST /v1/github/graphql` | `{query, variables}` |
| `/git/github.com/<owner>/<repo>.git` | git smart HTTP (`git -c http.extraHeader="Authorization: Bearer <token>" push $THRONG_BROKER_URL/git/github.com/o/r.git`) |
| `POST /v1/vercel` | `{method, path, body}` (team scoped) |
| `POST /v1/vercel/rollback` | `{project}` |
| `POST /v1/gmail/send` | `{to, subject, text}` (scope `gmail.send`) |
| `POST /v1/gmail/search`, `/get`, `/modify` | `{q, max}`, `{id}`, `{id, add, remove}` |
| `POST /v1/vault/put`, `/get`, `/list` | `{name, value}`, `{name}` |

Rules the broker applies whatever the client asks are listed in the 0.5.7 changelog; `throng economy broker log` checks the call log's hash chain and prints the last calls.

### Owner actions

`throng economy owner-actions [--all] [--json]`, `owner-done <id> [--note]`, `owner-decline <id> [--note]`. A request has a kind (`captcha`, `phone`, `identity`, `payment_card`, `signature`, `authorization`, `login`, `other`), the platform, the one thing needed, the detail, and the job; an open request for the same kind, platform and need is reused, not repeated.

### Built-in effectors added in 0.5.7

| key | value | notes |
|---|---|---|
| `send_message:email` (or `:gmail`) | `builtin:gmail` | through the broker; `executor.email.gmail_from` must contain the identity |
| `create_account` | `builtin:browser-signup` | `[executor.signup] mailbox` (plus addresses `user+<platform>@domain`), `contact_name`; the agent's `plan`: `signup_url`, `steps` with `{email}`, `{password}`, `{company}`, `{name}`, `{address}` |
| `spend:base` (or `spend:x402`) | `builtin:usdc-base` | gasless USDC from the operations wallet: the plan's `x402_url` (pay an x402 API) or `to`. `[executor.spend]`: `enabled` (default false), `key_file`, `rpc_url`, `max_tx_usd`, `max_day_usd`, `buffer_usd`, `sweep_to` (must be a payout destination), `denylist`, `router_url`, `router_token_file`. Funding: router UCI `x402_ops_pay_to` (the wallet's address, `throng economy ops-wallet`) and `x402_ops_share` |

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
| `services-state.json` | the runner's services: revision, port, user, running |
| `listing.key` | the listing key (mode 600; signs directory sign-ins, holds no funds) |
| `state.json` | connector cursors, strategies, tick counters, ledger and actions anchors |
| `opportunities.json` | the last ranked discovery pass with evidence and market heat |
| `market.json` | the paid x402 Bazaar resources of the last pass (incumbents for proposals) |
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
  strategies. x402 payments to the wallet count for a strategy when they
  went through the node's gateway (`settlements_file`); other payments to a
  wallet the company already uses carry no strategy.
* The listing tool registers with x402scan only; other indexes import from
  it, and Coinbase's Bazaar lists a resource after its first settlement
  through the CDP facilitator.
* Email opt-outs come back through the gateway's link; replies are not read.
* Validation looks at one day of the top payee's payments; a category with
  several busy sellers is undercounted.
