# PkgPulse

`PkgPulse` is a pipeline for characterizing upstream package stewards by
likely responsiveness.

PkgPulse helps answer the question: if a package has a serious security bug,
do the upstream package stewards have the continuity and resources to patch it
quickly?

## What The Pipeline Does

Today the pipeline:

- fetches and verifies distro package indexes (Debian/Ubuntu)
- parses package metadata into per-package JSON records
- extracts and normalizes GitHub homepage links
- fast-paths obvious likely responsive stewards from a checked-in registry
- uses Codex to classify unresolved GitHub owners as likely responsive,
  unclear, or unlikely responsive
- uses GitHub's API to classify the remaining owners as users,
  organizations, or missing owners

This gives a funnel:

`packages -> GitHub owners -> known likely responsive stewards -> LLM-responsive
assessments -> remaining owners -> GitHub user/org split`

## Current Results

### Package and GitHub coverage

- `69,545` package records ingested
- `20,066` package records with a `github.com` homepage
- `979` GitHub package records fast-pathed by the checked-in responsive
  steward registry

### Responsive classification

- the first `3` Codex batches analyzed `150` unresolved GitHub owners
- `94` were classified as likely responsive
- `14` were classified as unclear
- `42` were classified as unlikely responsive

### Remaining owners

- `56` owners remained after that first bounded pass
- `50` of those `56` owners have been profiled through GitHub
- among those `50` profiled owners, GitHub classifies:
- `37` as users
- `12` as organizations
- `1` as missing

The responsive-steward and owner-profile stages are still operating on an
early bounded subset of the unresolved owner universe. The current full
unresolved owner set is larger.

The latest results are committed in this repo, see: `pipeline/`

## Requirements

You need:

- a Rust toolchain with `cargo`
- `curl`
- `gzip`
- `sha256sum`
- `gh` with a working authenticated session
- `codex`
- network access for package downloads and GitHub queries

## Quick Start

Check local tools:

```bash
cargo run -- check-prerequisites
```

Run the current pipeline:

```bash
cargo run -- run-pipeline
```

This command runs the current active funnel end to end with bounded defaults
for the expensive owner-analysis stages.

The CLI also exposes subcommands for each individual pipeline step when you
want to run, inspect, or debug one stage at a time.

## Repository Layout

- `src/` contains the CLI and pipeline stages
- `pipeline/inputs.json` defines reproducible raw input sources
- `pipeline/responsive-stewards.json` is the checked-in responsive steward registry
- `pipeline/steps/` contains reproducible pipeline outputs and caches

The current stage layout is:

- `00` fetch raw archives
- `01` extract raw package files
- `02` ingest package records
- `03` summarize homepage domains
- `04` normalize GitHub homepages
- `05` classify known responsive stewards
- `06` inspect GitHub repositories
- `07` infer institutional homes
- `08` analyze responsive stewards with Codex
- `09` inspect remaining GitHub owner profiles

Stages `06` and `07` are still exploratory. The main active funnel today is
`04 -> 05 -> 08 -> 09`.
