# `throng scout`

Discovers open-source components, screens them by measurement and writes
integration goals. Selection between measured arms is `throng decide`'s job
(docs/decide.md).

```
throng scout discover [--queries <file.toml>]
throng scout import <file.jsonl>
throng scout probe [<id>... | --all | --retry-failed] [--kind rust-crate|python-pkg]
throng scout plan [--max N]
throng scout status
```

All take `--root <dir>` (default `.`). Files live in `<root>/.throng/scout/`.

## Catalog

`catalog.jsonl`, one entry per line:

```
{id, name, url, kind, package, version, license, license_source, language, domain,
 stars, downloads, last_activity, capability, integration_point, measurable_test,
 windows_install, facts_sources, origin, provenance: [{query, url, fetched_at, response_blake3}]}
```

`kind` is `rust-crate`, `python-pkg`, `binary`, `lean-lib`, `model`, `dataset`
or `other`; `origin` is `api`, `llm` or `human`. A `package` may carry a registry
prefix (`pypi:`, `crates:`, `crates.io:`, `cargo:`, `npm:`, `hf:`); it is stripped
on import and on probe. Two optional fields are used by the probe: `module` (python import name) and `path` (install from this local
folder instead of the registry).

Entries are merged by url (scheme, `www.`, `.git` and, on the four known hosts,
letter case are ignored). Facts reported by an API (license, version, stars,
downloads, activity) win over written ones; written descriptions (capability,
integration point, measurable test, kind) win over API descriptions.

`import` requires `id`, `name`, `url`, `kind` and `origin`. One bad line refuses
the whole file and names its line number.

## Discovery

A queries file has `[[query]]` tables: `source` (`github`, `crates`,
`huggingface`, `pypi`), `query` (for `pypi`, a package name), `domain`, `limit`
(default 10). Without `--queries` the built-in list
(`crates/harness/src/scout/queries.toml`) is used.

Each entry records the URL, time and blake3 of the responses it came from.
GitHub requests carry `GITHUB_TOKEN` or `GH_TOKEN` when set; rate limits (403
or 429) are waited out from `retry-after` or the reset header, up to 3 times.
The default list exceeds GitHub's unauthenticated search rate, so without a
token it spends time waiting. crates.io gets at most one request a second, and
one extra request per hit reads the license. A failed query is reported and the
rest still run. A GitHub repository is `lean-lib` or `other`: it has no install
screen until an entry names a package for it.

## Probe

One entry at a time.

* License: names that are not SPDX ids ("MIT License", "BSD", "Apache 2.0",
  "Apache Software License", "MPL 2.0", "GPLv3", "LGPL", ...) and Trove
  classifiers ("License :: OSI Approved :: MIT License") are first mapped to
  SPDX (generic BSD counts as BSD-3-Clause). When the license field is empty or
  not recognized, the PyPI classifiers (`info.classifiers`, fetched for
  registry python entries) are used. Several classifiers all apply (worst
  class). The original string and the SPDX it mapped to are both in the probe
  log; anything unrecognized stays `unknown`. The SPDX expression is classed `permissive`, `weak-copyleft`,
  `strong-copyleft` or `unknown`. `OR` takes the best side, `AND` the worst.
  `link_ok` is 1 for permissive and MPL-2.0; `process_ok` is 1 unless unknown.
* `rust-crate`: `cargo new`, `cargo add <package>@<version>`, `cargo build`
  (`CARGO_BUILD_JOBS=2`, 15 minutes) in a temporary folder, then deleted.
* `python-pkg`: a new venv, `pip install <package>==<version>`,
  then the import check, then deleted. The module is the entry's `module` when
  given; otherwise the installed distribution's top-level modules are read
  (`top_level.txt`, then `RECORD`, via `importlib.metadata`) and tried in turn
  until one imports, with the package name (`-` as `_`) as the last guess.
* Other kinds: `probe_skipped`.

Installing runs the component's own build code. Variables whose names contain
`API_KEY`, `TOKEN`, `SECRET` or `PASSWORD` are blanked, but this is **not** a
sandbox: probe untrusted catalogs in a container or VM.

`--retry-failed` re-probes the entries whose latest probe has `install_ok`,
`build_ok` or `process_ok` 0 (optionally only a `--kind`), so improved
classification applies to an existing catalog. It appends new rows; old rows
and logs are never rewritten.

Each probe writes `probes/<id>/<ms>.log` and one row in the `throng eval`
results format (suite `scout-probe`, arm `probe`, metrics `link_ok`,
`process_ok`, `build_ok` or `install_ok` or `probe_skipped`, `secs`) to
`probes/results.jsonl` and to `probes/<id>/results.jsonl`. Rows of different
kinds have different metrics, so import the per-entry file:

```
throng decide import scout-<id> --results .throng/scout/probes/<id>/results.jsonl
```

The row's `rescore_command` is `throng scout probe <id>`; the last line it prints
is the metrics without `secs`, which a second run is not expected to reproduce.

## Plan and status

`plan` writes `goals/<NN>-<id>.sonnet.txt` for every entry whose latest probe
has `process_ok` 1 and `build_ok` or `install_ok` 1, ordered by measured
seconds, cheapest first, replacing earlier goal files. `--max N` writes only the
first N. A goal states whether the component may be linked or must run as an
external process, and asks for a cargo feature or eval arm (the path without it
stays the default), tests and a `throng eval` measurement.

`status` prints id, kind, license class, latest probe, whether a goal exists and
the latest action of the decision `scout-<id>`.
