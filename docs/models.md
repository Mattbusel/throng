# Model registry, calibration and routing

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
