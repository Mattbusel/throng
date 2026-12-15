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
throng economy act '<action JSON>' [--strategy S] [--why TEXT]   # exit 0 ran, 3 forbidden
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
6. `status.json` and a `journal.log` line are written.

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

Pending income is shown apart and is not net. Each entry carries its source,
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

    spendable = max(0, realized net + seed capital)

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

## The coordinator interface

```rust
pub trait Coordinator {
    fn submit(&mut self, cleared: &Cleared, strategy: Option<&str>, budget_usd: f64) -> Result<String>;
    fn state(&self, id: &str) -> Option<JobState>;
    fn schedule_entry(&self, minutes: u32, command: &str) -> String;
}
```

The built-in `FileCoordinator` appends jobs to `jobs.jsonl`; authorized
workers append `{"ev":"done"|"failed","id":..}` to the same file. The router
coordinator implements the same trait by sending each job as a task to an
enrolled worker. A job always carries the action and the limits it was
cleared under.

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
| `jobs.jsonl` | jobs for workers (event log) |
| `state.json` | connector cursors, strategies, tick counters, ledger and actions anchors |
| `opportunities.json` | the last ranked discovery pass with evidence |
| `status.json` | what `status` and the CGI endpoint serve |
| `journal.log` | one line per tick |
| `.throng/decide/economy/` | decide spec, arms and evidence for the scale gate (`throng economy` only) |

## Limits

* Apify Store, RapidAPI and Zyla publish no earnings API the node can read, so
  income there is not in the ledger and strategies there are not started.
* The node decides, limits and logs outward work; building and running an
  endpoint, sending a message or making a payment is done by the worker that
  takes the job.
* Validation looks at one day of the top payee's payments; a category with
  several busy sellers is undercounted.
