# Models: plan lanes, registry, calibration and routing

## Your ChatGPT plan, through Codex (Experimental)

throng can use the Codex CLI, signed in with your ChatGPT account, as its
model. It is the ChatGPT counterpart of the `claude-code` lane, which uses your
Claude plan. You need no API key.

**Setup**

1. Install Codex: `npm install -g @openai/codex`, or install the Codex app
   (throng finds the CLI the app ships with).
2. Run `codex login` and sign in with ChatGPT.
3. Run `throng doctor`. It shows a line like
   `ok  Codex: signed in with ChatGPT (codex/gpt-6.3-astra uses your ChatGPT plan)`
   and the model throng will start with.
4. Run `throng -p "make the failing tests pass" --model codex`, which uses the
   model Codex reports as its default. Name a model with
   `--model codex/<model>`, and add a reasoning effort with
   `--model codex/<model>@high`. To make it the default, set
   `lead = "codex/default"` under `[models]` in your config.

When no model is configured, throng picks one in this order: an API key in the
environment, then a signed-in Claude Code (your Claude plan), then a running
Ollama, then Codex signed in with ChatGPT (your ChatGPT plan). Local stays
local: Codex is picked only when nothing else is available. The first time it
is, throng prints one line on stderr saying that prompts and repository
content now go to OpenAI through Codex; pin another model with `--model` or
`[models] lead` to avoid it.

**Where throng looks for `codex`:** `THRONG_CODEX` (when set, the only place it
looks), then `codex` on PATH, then on Windows the newest Codex app's bundled
CLI, then on macOS `Codex.app/Contents/Resources/codex` in `/Applications` or
`~/Applications` (not yet tested on a Mac). The Windows app folder can't be
listed by most users, so throng reads the per-user package list in the
registry instead.

**What one call does:** throng runs one `codex exec --json` with the prompt on
stdin, in an empty temporary folder that is deleted afterwards. throng's
instructions replace Codex's own agent prompt. Tools use throng's text
protocol, and throng runs them in its own sandbox, exactly as it does for
every other model.

What throng enforces on every call:

- Codex runs with its read-only sandbox and approvals set to never, with
  throng's instructions, and with its shell and exec tools switched off
  (`--disable shell_tool`, `--disable unified_exec`). A Codex that does not
  know one of these switches fails the call with "update Codex"; throng never
  runs it without them.
- If Codex's events show it running anything itself during a call (a command,
  a file change, an MCP tool call, a web search, or an item type a later Codex
  adds), throng refuses the call and does not use its answer.
- The call runs in its own process group (Unix) or Job Object (Windows). When
  it times out (`THRONG_CODEX_CALL_TIMEOUT`, default 600 s) or the turn is
  cancelled, every process it started ends, including the native `codex`
  behind npm's `codex.cmd` or node launcher.

What throng also asks for, and drops with a one-time warning on stderr when the
installed Codex does not know the switch: web search off, your
`~/.codex/config.toml` (MCP servers, notify commands, service tier) not loaded
(`--ignore-user-config`; only its login is used), and Codex's apps, plugins,
browser and computer use, hooks, sub-agents and background daemon switched
off. The warning names the switch; updating Codex (`codex update`) restores
it.

**What is billed where**

- Calls count against your ChatGPT plan's Codex usage limits. throng charges
  nothing.
- The verdict says `billed_to: "chatgpt-plan"`. `usd_list_equivalent` is what
  the same tokens would cost at OpenAI's API list price for that model, from
  the bundled `llm_prices` table. Labels read "list-price equivalent, billed
  to your ChatGPT plan".
- Codex's current default, `gpt-6.3-astra`, is not in the bundled table
  (llm-prices 1.8.1). throng prices it from a short, dated fallback list: $8
  in, $40 out, $0.40 cached and $10 for 30-minute cache writes per million
  tokens, checked 2026-12-15 against the llm-prices live feed. A row in a
  newer bundled table replaces the fallback.
- Any other model the bundled table doesn't list yet is recorded as unpriced
  and counted at $0, and its tokens are still reported.
- If Codex is signed in with an API key, or `CODEX_API_KEY` is set, Codex bills
  that key and throng reports `api`.
- Codex counts cached prompt tokens inside its input count. throng reports
  them separately as `cache_read`, so `tokens_in` is the uncached part.
- How much of your plan's usage limit a fix uses has not been measured.

**Measured (Demonstrated, Dec 18 2026):** 5 small Python repositories, each
with one failing test out of three, run with
`throng -p "make the failing test pass" --json --model codex/gpt-6.3-astra`.
All 5 ended `verified_change` (exit 0), and all 3 tests passed afterwards in
each. A fix took 3 or 4 Codex calls and 10.6 to 18.2 s of wall time. Over
all 5: 55,567 uncached input tokens, 34,048 cached and 1,316 output tokens.
That is $0.51 at OpenAI's list price for GPT-6.3-Astra ($8 in, $40 out,
$0.40 cached per million tokens). Setup: one Windows PC, Codex CLI
0.179.0-alpha.5.1 from the Codex app, a debug build of throng. These are small
fixtures, not a benchmark.

**A cross-provider examiner (Experimental):** the proof gate ships in 0.6.0,
and its examiner is a model spec like every other role.
`[proof] examiner = "codex/<model>"` (or `--examiner codex/<model>`) selects
this lane as the examiner, for example to check a Claude-plan worker's change
with a different provider. It has not yet been run with a Codex examiner.

## Model registry

New models appear every week. throng turns each one into a routable resource
only after measuring it, and nothing leaves your machine except the public
catalog GETs below.

## `throng models sync`

Builds `~/.throng/models.json` (`THRONG_HOME` is respected) from:

- the OpenRouter catalog, `GET https://openrouter.ai/api/v1/models` (no key
  needed): id, context length, prompt/completion/cache prices, tool support.
  `:free` variants are $0;
- the `llm_prices` table, for direct-provider prices (Anthropic, OpenAI,
  Gemini, DeepSeek, Groq, Together, Fireworks, Mistral, xAI);
- the local Ollama tag list (`GET /api/tags`) when Ollama is running (`OLLAMA_HOST`
  respected); local models are free;
- the models named in your throng config (roles and pool).

The same model on several routes is one entry (`anthropic/claude-sonnet-4.5` on
OpenRouter and `claude-sonnet-4-5` direct). Each entry has `id`, `routes`
(provider + the model name that provider uses + prices per million tokens,
with cache rates when known), the cheapest price, `context`, `free` and
`first_seen`. Ids not in the previous registry are printed as new. If the
OpenRouter fetch fails, the previous registry is kept untouched.

OpenRouter itself is a provider (`openrouter`, base `https://openrouter.ai/api/v1`,
key from `OPENROUTER_API_KEY`; free models work with a free key). Write models as
`openrouter/<vendor>/<model>`.

## `throng models calibrate [--models a,b | --new] [--max-usd X]`

Runs the suite in `crates/harness/calib/` (version in `suite.json`) on each
model through its route (a direct route when its key is set, else OpenRouter,
else local): 6 single-file bug fixes (Rust and Python), 3 evolve micro-problems
with evaluators and 3 code-reading questions with exact answers. Edit tasks are
written to a scratch project and built and tested by the verification engine;
read tasks need the exact answer. Each result is appended to
`~/.throng/outcomes.jsonl` (model, task kind, passed, tokens, cost, latency). A
(model, task) pair already calibrated for the same suite version is skipped;
change a task and bump the version to recalibrate. `--max-usd` stops before the
run would exceed the budget; `--new` runs the models the last sync found.

## Routing

All outcomes are merged into one table by task kind: `outcomes.jsonl` plus the
ladder counters of every project (`knowledge/*/stats.json`).

`Router::pick(kind, max_rung, budget)` returns the model with the lowest
expected cost per verified pass: the pass rate is (passes + 1) / (attempts + 2)
(a Beta(1,1) prior), the cost of an attempt comes from the registry price and
the model's observed tokens, with a $0.0005 floor so a free model that keeps
failing is not free. `max_rung` limits the pick to the n+1 cheapest rungs and
`budget` caps the expected USD per attempt. A kind with no outcomes uses "bug".

**A new model must earn its place.** Models with project history are routable.
A model that only has calibration runs is admitted for a kind once it has at
least 3 runs there and beats the best established model on cost per verified
pass; it is never routed before calibration.

Used when you have not pinned models, and only once a registry exists:

- the cost ladder's start rung (when this repo has no verified success yet);
- the default worker (and planner/reviewer) in auto routing;
- `Router::bandit_prior(kind, id)` gives evolve's bandit a Beta prior from the
  global record.

## `throng models`

Lists the calibrated and newest models with price, context, pass rate,
attempts and `$/PASS`; `*` marks the current pick for a task kind. `--all` lists
everything, `--json` prints JSON.
