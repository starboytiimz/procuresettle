# Developer scripts and CLI tooling

This guide covers every tracked helper under [`scripts/`](../scripts/). Examples
are shown from the repository root. Unless noted otherwise, “no options” means
the script has no script-specific CLI flags; ordinary shell variables and
options consumed by the underlying command are not part of its interface.

## Offline / Local Dev

These commands operate on local files or run local build and test tools. The
read-only PO inspector is included here because it defaults to the local
network; it can also target another RPC endpoint as noted below.

| Script | Purpose, options, prerequisites, and example |
| --- | --- |
| [`calc-receipt-value.py`](../scripts/calc-receipt-value.py) | Independently calculates a receipt payout from local PO and receipt JSON, including quantity and integer-range validation. Python 3; no network or ledger writes. Required: `--po-file PATH`, `--receipt-file PATH`. Example: `python3 scripts/calc-receipt-value.py --po-file schemas/examples/valid-po.json --receipt-file schemas/examples/valid-receipt.json`. See [receipt calculator reference](RECEIPT-VALUE-CALCULATOR.md). |
| [`explain-error.py`](../scripts/explain-error.py) | Looks up ProcureSettle errors or explains a raw Soroban CLI error. Python 3; offline. Optional positional error value; `-l` / `--list`. Example: `python3 scripts/explain-error.py --list`. |
| [`generate-mock-po.py`](../scripts/generate-mock-po.py) | Generates local mock PO line JSON. Python 3; offline. Options: `--lines COUNT` (1–8, default 3), `--price BASE_UNITS` (default 100), `--qty QUANTITY` (default 10), `--output PATH` (otherwise stdout). Example: `python3 scripts/generate-mock-po.py --lines 3 --output /tmp/po-lines.json`. |
| [`movix-compatibility-proof.py`](../scripts/movix-compatibility-proof.py) | Verifies the pinned Movix checkout, fixture, blobs, and compatibility boundary, then independently recalculates fixture values. Python 3 standard library and Git; reads local files only. Required: `--movix-checkout PATH`; optional: `--output PATH`. Example: `python3 scripts/movix-compatibility-proof.py --movix-checkout /path/to/Movix`. |
| [`build-release.sh`](../scripts/build-release.sh) | Builds the optimized contract WASM with the locked Stellar CLI command. Requires Stellar CLI and the pinned Rust/WASM toolchain; writes the local build artifact. No options. Example: `./scripts/build-release.sh`. |
| [`check-size.sh`](../scripts/check-size.sh) | Reports whether the built contract WASM exceeds its fixed 45,000-byte warning threshold; the threshold warning does not fail the script. Requires the built artifact; no options. Example: `./scripts/check-size.sh`. |
| [`check-wasm-size.py`](../scripts/check-wasm-size.py) | Reports a local WASM artifact's size and SHA-256 and checks a size limit. Python 3; no network. Optional positional WASM path; `--max-size` (65,536 bytes by default), `--max-size-kb`, `--max-size-bytes` (takes precedence over KiB, which takes precedence over `--max-size`). Example: `python3 scripts/check-wasm-size.py --max-size-kb 45`. |
| [`clean.sh`](../scripts/clean.sh) | Removes build targets, untracked WASM, Python caches, `.pyc`, and `.tmp*` entries. Bash and repository root. Options: `-n` / `--dry-run`, `-i` / `--interactive`, `-y` / `--yes` (default), `-h` / `--help`. Destructive unless dry-run or declined. Example: `./scripts/clean.sh --dry-run`. |
| [`lint.sh`](../scripts/lint.sh) | Runs workspace Clippy with warnings denied. Requires Rust/Cargo and locked dependencies; local validation. No options. Example: `./scripts/lint.sh`. |
| [`lint-python.sh`](../scripts/lint-python.sh) | Runs Ruff lint and format checks on `scripts/` and `tests/`. Requires Ruff; local validation. No options. Example: `./scripts/lint-python.sh`. |
| [`parse-events.sh`](../scripts/parse-events.sh) | Runs workspace tests and filters their output for event-related lines. Requires Rust/Cargo and project test dependencies; tests run locally. No options. Example: `./scripts/parse-events.sh`. |
| [`test-verbose.sh`](../scripts/test-verbose.sh) | Runs Cargo tests with `RUST_BACKTRACE=1` and `--nocapture`. Requires Rust/Cargo; local tests. No options. Example: `./scripts/test-verbose.sh`. |

## Local Standalone Ledger

These scripts can start or transact against a local Stellar Quickstart ledger.
Normal proof and demo runs build/deploy contracts and submit local transactions;
they require a running local network unless the script starts it. See
[proof reproduction](PROOFS.md) for the maintained local proof workflow.

| Script | Purpose, options, prerequisites, and example |
| --- | --- |
| [`start-quickstart.sh`](../scripts/start-quickstart.sh) | Starts the pinned local Quickstart container and waits for Horizon readiness. Requires Docker, `curl`, and `jq`; normal invocation pulls/starts a container and binds ports 8000–8002. Options: `--help` / `-h`, `--stop`; environment overrides: `QUICKSTART_CONTAINER`, `QUICKSTART_IMAGE_DIGEST`, `QUICKSTART_IMAGE_TAG`. Example: `./scripts/start-quickstart.sh --help`. |
| [`setup-identities.sh`](../scripts/setup-identities.sh) | Creates or reuses buyer, supplier, and issuer identities, requests funding, and writes a mode-600 mapping file. Requires Stellar CLI and Friendbot access. Options: `--network NAME` (default `local`), `--config-dir PATH`, `--output PATH`, `-h` / `--help`; environment overrides include `NETWORK`, `STELLAR_CONFIG_DIR`, `XDG_CONFIG_HOME`, and `IDENTITIES_FILE`. Changing the network to Testnet causes public funding requests. Example: `./scripts/setup-identities.sh --help`. |
| [`demo-flow.sh`](../scripts/demo-flow.sh) | Runs create/accept/fund/receipt/settle on the selected network. Requires Docker, Stellar CLI 28.1.0, Rust 1.95.0 with `wasm32v1-none`, and a running local network for the default `local` scope. Options: `--network NAME` (default `local`), `--config-dir PATH`, `--po-id ID` (default 125), `-h` / `--help`; environment overrides: `NETWORK`, `STELLAR_CONFIG_DIR`, `PO_ID`. Normal runs deploy and submit transactions. Example: `./scripts/demo-flow.sh --help`. |
| [`inspect-po.py`](../scripts/inspect-po.py) | Reads a deployed PO header and lines as JSON; contract calls use `--send=no`. Requires Python 3, Stellar CLI, and a reachable configured network or RPC endpoint. Required: `--contract-id ID`, `--po-id ID`; choose `--network NAME` (default `local`) or `--rpc-url URL`. Example: `python3 scripts/inspect-po.py --contract-id "$CONTRACT_ID" --po-id 1 --network local`. |
| [`local-flagship-proof.py`](../scripts/local-flagship-proof.py) | Proves flagship settlement, changed quantities, stale receipts, and repeat-run behavior on protocol-28 standalone local. Requires Stellar CLI 28.1.0, local identities/SAC with enough buyer funds for six 100-unit fundings, and the expected WASM artifact. Required: `--config-dir`, `--issuer-identity`, `--buyer-identity`, `--buyer-address`, `--supplier-identity`, `--supplier-address`, `--sac-id`; optional: `--wasm`, `--expected-wasm-size`, `--expected-wasm-sha256`, `--report-dir`, `--dry-run`. Normal mode deploys and transacts; dry-run validates inputs without network calls. Example: `python3 scripts/local-flagship-proof.py --help`. |
| [`local-cancellation-proof.py`](../scripts/local-cancellation-proof.py) | Proves joint cancellation and refund of the unpaid remainder, including a failed one-party attempt. Requires Stellar CLI 28.1.0, protocol-28 local identities/SAC with at least 100 buyer base units, and Python proof dependencies (`stellar-sdk` 13.1.0). Required: `--config-dir`, `--issuer-identity`, `--buyer-identity`, `--supplier-identity`, `--buyer-address`, `--supplier-address`, `--sac-id`; optional: `--wasm`, `--expected-wasm-size`, `--expected-wasm-sha256`, `--report-dir`, `--dry-run`. Normal mode deploys and transacts; dry-run validates inputs without network calls. Example: `python3 scripts/local-cancellation-proof.py --help`. |

## Public Testnet

The following commands can affect the public Testnet: they may request funding,
create assets, deploy contracts, submit transactions, or consume Testnet fees.
Review configuration and arguments before normal execution; `--help` examples
below do not submit transactions.

| Script | Purpose, options, prerequisites, and example |
| --- | --- |
| [`fund-testnet-account.sh`](../scripts/fund-testnet-account.sh) | Requests Friendbot funding for a public `G...` key and polls Horizon. Requires `curl`. Required positional public key; options: `--timeout SECONDS` (60), `--interval SECONDS` (2), `--curl-timeout SECONDS` (15), `-h` / `--help`; environment overrides: `FRIENDBOT_URL`, `HORIZON_URL`. Example: `./scripts/fund-testnet-account.sh --help`. |
| [`testnet-flagship-proof.py`](../scripts/testnet-flagship-proof.py) | Runs the flagship settlement proof across three isolated Testnet POs and records transaction details. Requires Stellar CLI 28.1.0, funded Testnet identities in a private config, and expected WASM. Required: `--config-dir`, `--issuer-identity`, `--buyer-identity`, `--supplier-identity`; optional: `--wasm`, `--report-dir`, `--sac-id`, `--resume-contract`, `--resume-control-po`, `--resume-receipt2-hash`, `--deployment-hash`, `--prior-transactions`, `--resume-changed-po`, `--resume-changed-create-hash`, `--resume-control-complete`. Resume options must be supplied in the documented combinations. Normal mode creates an asset/SAC, deploys, and submits public transactions. Example: `python3 scripts/testnet-flagship-proof.py --help`. |
| [`movix-testnet-proof.py`](../scripts/movix-testnet-proof.py) | Runs the bounded Movix fixture compatibility proof, including settlement and stale-receipt checks. Requires Stellar CLI 28.1.0, pinned Movix checkout, expected WASM, and private config. Required: `--config-dir`, `--movix-checkout`; optional: `--wasm`, `--report-dir`, `--issuer-identity`, `--buyer-identity`, `--supplier-identity`, `--reuse-identities`, `--resume-sac-id`, `--resume-contract-id`, `--resume-po-id`, `--audit-completed-po-id`, `--stale-transcript`, repeatable `--deployment-hash`, repeatable `--fetch-hash`, `--prior-transactions`. Normal mode may fund identities, issue an asset, deploy, and submit public transactions. Example: `python3 scripts/movix-testnet-proof.py --help`. |

## Security / Hygiene

These helpers validate repository contents or dependencies. `forgeguard/merge.sh`
is an exception: its default mode can post to GitHub and merge qualifying pull
requests; use its dry-run setting unless those effects are intended.

| Script | Purpose, options, prerequisites, and example |
| --- | --- |
| [`check-fmt.sh`](../scripts/check-fmt.sh) | Checks Rust formatting. Requires Rust/Cargo; read-only validation. No options. Example: `./scripts/check-fmt.sh`. |
| [`check-formatting.sh`](../scripts/check-formatting.sh) | Checks tracked text files for trailing whitespace and a final newline. Requires Git and standard shell utilities; read-only. No options. Example: `./scripts/check-formatting.sh`. |
| [`check-git-identity.sh`](../scripts/check-git-identity.sh) | Checks configured Git name and email. Requires Git; reads local configuration. No CLI options; `EXPECTED_GIT_NAME` and `EXPECTED_GIT_EMAIL_DOMAIN` override expectations. Example: `./scripts/check-git-identity.sh`. |
| [`check-repo-hygiene.sh`](../scripts/check-repo-hygiene.sh) | Checks for disallowed editor/devcontainer configs, binaries/fonts, npm lifecycle hooks, and auto-run task settings. Requires Git and shell utilities; read-only. Optional positional `REF` checks Git objects without checkout; without it, checks tracked working-tree files. Example: `./scripts/check-repo-hygiene.sh HEAD`. |
| [`verify-evidence-checksums.py`](../scripts/verify-evidence-checksums.py) | Verifies evidence `SHA256SUMS`, including missing and unlisted files. Requires Python 3; reads local evidence. Option: `-v` / `--verbose`. Example: `python3 scripts/verify-evidence-checksums.py --verbose`. |
| [`security-audit.sh`](../scripts/security-audit.sh) | Runs `cargo audit --deny warnings` and forwards supplied arguments. Requires Cargo, `cargo-audit`, and the lockfile; may access the advisory database. Example: `./scripts/security-audit.sh`. |
| [`forgeguard/test-scan.sh`](../scripts/forgeguard/test-scan.sh) | Regression-tests the PR scanner with temporary Git repositories and synthetic cases. Requires Bash and Git; temporary test data is created and removed. No options. Example: `./scripts/forgeguard/test-scan.sh`. |
| [`forgeguard/scan-pr.sh`](../scripts/forgeguard/scan-pr.sh) | Scans two Git refs and the head tree for hygiene and malware-pattern findings; it reads Git objects and does not check out or execute PR code. Requires Git, Bash, grep, awk, and related shell utilities. Exactly two positional refs: `BASE_REF HEAD_REF`; no flags. Exit codes: 0 clean, 1 review-only findings, 2 blocking findings, 3 scanner error. Example: `./scripts/forgeguard/scan-pr.sh main HEAD`. |
| [`forgeguard/merge.sh`](../scripts/forgeguard/merge.sh) | Scans open PRs, posts scan status/comments, and may merge only when configured gates pass. Requires `gh`, `jq`, `git`, and GitHub credentials. No positional args or flags; configured by `GH_TOKEN`, `FORGEGUARD_REPO`, and optional `FORGEGUARD_PR`, `FORGEGUARD_BRANCHES`, `FORGEGUARD_MERGE_METHOD`, `FORGEGUARD_REQUIRED_CHECKS`, `FORGEGUARD_IGNORED_CHECKS`, `FORGEGUARD_HOLD_LABELS`, `FORGEGUARD_DRY_RUN`, and `FORGEGUARD_AUTO_MERGE`. Default mode can write to GitHub and merge; dry-run suppresses writes but still reads GitHub data and fetches refs. Example: `FORGEGUARD_REPO=owner/repo FORGEGUARD_DRY_RUN=1 ./scripts/forgeguard/merge.sh`. |

For detailed proof setup and recorded boundaries, see [proof reproduction](PROOFS.md)
and the [evidence record](EVIDENCE.md). For standalone offline payout math, see
the [receipt calculator reference](RECEIPT-VALUE-CALCULATOR.md).
