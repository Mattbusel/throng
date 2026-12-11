# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-12-11

### Added

- `agentguard scan` with text, JSON and SARIF 2.1.0 output, `--fail-on`,
  `--no-network`, `--history-depth`, `--base` and `--min-age-days`.
- `agentguard rules` and `agentguard explain <RULE_ID>`; rule documentation is
  embedded in the binary and in SARIF `help.markdown`.
- Rules AG101-AG105 (risky AI-agent GitHub workflows and composite actions).
- Rules AG201-AG203 (secrets in agent configuration, committed local settings,
  secrets in git history).
- Rules AG301-AG302 (non-existent or freshly published dependencies added to
  npm, PyPI and crates.io manifests).
- Rules AG401-AG405 (unsafe MCP server and agent permission configuration).
- Inline `agentguard:ignore [RULE...]` suppression and `.agentguard.toml`
  rule/path ignores.
- Composite GitHub Action that builds agentguard from source and uploads SARIF
  to GitHub code scanning.
