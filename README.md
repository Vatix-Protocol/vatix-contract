# Vatix Contracts

Soroban smart contracts for the Vatix prediction market protocol on Stellar.

## Overview

Core smart contracts powering Vatix prediction markets, written in Rust for the Stellar Soroban platform.

## Contracts

| Contract | Crate | Status | Description |
|---|---|---|---|
| **Market** | `contracts/market` | ✅ Complete | Market creation, position trading, oracle resolution, and settlement |
| **Treasury** | `contracts/treasury` | ✅ Complete | Protocol fee collection from withdrawal events; admin-controlled fee withdrawal |
| **Outcome Token** | `contracts/outcome-token` | ✅ Complete | Fungible SAC-compatible tokens representing YES/NO market outcomes |
| **Resolution** | `contracts/resolution` | ✅ Complete | Standalone oracle-based outcome resolution with dispute window |

### Outcome Token SAC metadata

Each Outcome Token contract instance is initialized with SAC-compatible metadata, matching the `OutcomeTokenContract::initialize` / `set_metadata` implementation in `contracts/outcome-token/src/lib.rs`:

| Field | Type | Source | Notes |
|---|---|---|---|
| `name` | `String` | Set at `initialize`, mutable via `set_metadata` (admin only) | Human-readable token name, e.g. `"Vatix YES Token"` |
| `symbol` | `String` | Set at `initialize`, mutable via `set_metadata` (admin only) | Ticker symbol, e.g. `"vYES"` / `"vNO"` |
| `decimals` | `u32` | Compile-time constant, not stored | Fixed at `7`, matching the Stellar Asset Contract (SAC) standard |

`name`, `symbol`, and `decimals` are exposed via the `name()`, `symbol()`, and `decimals()` getters.

### Optional Market integrations

The Market contract can optionally wire supporting modules via admin-configured contract addresses. Once registered:

1. `set_treasury` registers a Treasury contract address that receives fee deposits from `withdraw_unused_collateral`.
2. `set_outcome_token_contract` registers an Outcome Token contract that mints/burns tokens when market positions change.
3. `set_resolution_contract` registers a Resolution contract that gates `resolve_market` until a candidate is finalized.
4. When configured, `withdraw_unused_collateral` computes a fee, transfers it to the Treasury, and records it via `collect_fee`.
- **Market Contract**: Market creation, trading, and settlement logic
- **Treasury**: Fee collection and protocol management
- **Outcome Token**: Mint/burn YES/NO outcome share tokens
- **Resolution Contract**: Challenge-window lifecycle for oracle resolution candidates

See [`docs/cross-contract-call-graph.md`](docs/cross-contract-call-graph.md) for the full edge-by-edge call graph, authorization requirements, and registration prerequisites.

## Tech Stack

- **Language**: Rust
- **Platform**: Stellar Soroban
- **Testing**: Soroban SDK test utilities
- **Build**: Cargo

## Documentation

### Security

Please review our [Security Policy](SECURITY.md) for information on reporting contract vulnerabilities.

### Hardening follow-up issue archives

The following issue archives document the repo’s residual hardening follow-ups for authz, observability, and the contributor operating model:

- [COMPLETE_ISSUE_966.md](COMPLETE_ISSUE_966.md) — follow-up 4 across authz, ops-safe logging, and docs
- [COMPLETE_ISSUE_967.md](COMPLETE_ISSUE_967.md) — follow-up 5 across authz, runbooks, and fail-closed policy
- [COMPLETE_ISSUE_968.md](COMPLETE_ISSUE_968.md) — follow-up 6 across client trust, traceability, and rollback controls
- [COMPLETE_ISSUE_969.md](COMPLETE_ISSUE_969.md) — follow-up 7 across final authz and docs hardening

### Storage Migrations

The Market contract uses storage versioning to ensure data integrity across upgrades. See comprehensive documentation:

- **[Storage Migration Guide](contracts/market/STORAGE_MIGRATION_GUIDE.md)** - Complete guide for handling storage version bumps, including:
  - [Reviewer checklist for `StorageKey` table drift](contracts/market/STORAGE_MIGRATION_GUIDE.md#reviewer-checklist-storagekey-table-drift) - how to verify the `StorageKey` enum and the `lib.rs` storage table stay in sync
  - When to bump storage version
  - Step-by-step migration procedures (testnet & mainnet)
  - Testing strategies
  - Rollback and recovery procedures
  - Common pitfalls and solutions
  
- **[Migration History](contracts/market/MIGRATION.md)** - Specific changes and data migration notes

- **[Cross-Contract Upgrade Playbook](scripts/upgrade/UPGRADE_PLAYBOOK.md)** - Executable, multi-contract upgrade safety net covering Market, Treasury, Resolution, and Outcome Token together: deploy order, WASM hash pinning, the storage version compatibility matrix, a dual-read migration template for the next storage bump, a staging dry-run checklist, and rollback. Run `bash scripts/upgrade/check-upgrade.sh` for a scripted pass/fail dry-run; see the `upgrade-dry-run` CI job in `.github/workflows/ci.yml` for how it's enforced automatically.

**Quick Reference:**
- Current storage version: `3`
- Always bump version for: field changes, type changes, semantic changes to stored data
- Migration is required when deploying with a new storage version

### Treasury Storage

- **[Treasury Storage Layout](docs/treasury-storage.md)** - Complete `StorageKey` reference for the Treasury contract, including:
  - Every key, its storage tier (instance vs persistent), value type, and description
  - Storage version history
  - Notes on the version guard and fee token registry

**Quick Reference:**
- Current storage version: `3`
- Always bump version for: field changes, type changes, semantic changes to stored data
- Migration is required when deploying with a new storage version

<!-- ## Project Status

🚧 **Early Stage** - Contract architecture and specifications in progress -->

## Current Status

| Area | Status | Notes |
| --- | --- | --- |
| Binary outcome markets | Complete | Yes/No market creation and lifecycle logic are implemented in the market contract. |
| Share minting and trading | In progress | Core contract flows are in place, with continued validation and integration work. |
| Oracle-based resolution | Complete | Ed25519 verification and fail-closed adapter protection are implemented. |
| Fee distribution | Planned | Treasury routing and fee accounting still need fuller implementation. |
| Market expiration and settlement | In progress | Settlement flows are defined and exercised in tests, with further hardening underway. |

## Recent Features

### Close Market to Deposits (v1.2)

Allows administrators to prevent new collateral deposits into a market while preserving all other functionality (trading, withdrawals, and settlement). 

**Use Cases**:
- Prevent new positions when approaching market expiration
- Lock down markets during resolution or dispute windows
- Manage market liquidity and exposure

**API**: 
```rust
pub fn close_market_to_deposits(env: Env, admin: Address, market_id: u32) -> Result<(), ContractError>
```

**Event**:
```
MarketClosedToDeposits {
    market_id: u32,
    admin: Address,
    closed_at: u64,
}
```

For detailed documentation, see [CLOSE_MARKET_FEATURE.md](CLOSE_MARKET_FEATURE.md).

## Resolution Lifecycle

The Market Contract still owns the final `resolve_market(market_id, outcome, signature)` state transition. The separate Resolution Contract adds the missing on-chain challenge window that mirrors the backend `ResolutionCandidate` flow:

1. `propose(proposer, market_id, outcome, signature, evidence_uri, challenge_window_seconds)` stores a signed candidate and publishes its `challenge_deadline`.
2. `challenge(challenger, candidate_id, challenge_uri)` can be called until the deadline. A challenged candidate cannot be finalized.
3. `finalize(finalizer, candidate_id)` succeeds only after the challenge window closes and returns the candidate payload.
4. The backend or registered factory then submits the finalized candidate to `MarketContract::resolve_market`, using the stored outcome and oracle signature.

`contracts/resolution` is intentionally a lifecycle and registration layer, not a replacement settlement engine. `initialize(admin, factory, market_contract)` registers the factory/market relationship so off-chain services can discover which resolution contract guards a market deployment.

## Event Catalog

> For the complete, up-to-date field reference across **all four contracts** (Market, Treasury, Resolution, Outcome Token), see [`docs/events-reference.md`](docs/events-reference.md) — the canonical schema reference for off-chain indexers. The table below covers a subset of Market events for a quick overview.

The Market Contract emits the following events for off-chain indexing and tracking:

| Event | Topics | Fields | Description |
|-------|--------|--------|-------------|
| `contract_initialized` | `admin` | `initialized_at: u64` | Emitted when the contract is initialized with an admin |
| `market_created` | `market_id` | `creator: Address`, `question: String`, `end_time: u64` | Emitted when a new market is created |
| `collateral_deposited` | `user`, `market_id` | `amount: i128`, `new_total: i128` | Emitted when a user deposits collateral into a market |
| `collateral_withdrawn` | `user`, `market_id` | `amount: i128`, `new_total: i128` | Emitted when a user withdraws collateral from a market |
| `position_updated` | `market_id`, `user` | `yes_shares: i128`, `no_shares: i128`, `locked_collateral: i128` | Emitted when a user's position is updated after trading |
| `trade_executed` | `market_id`, `user` | `quantity: i128`, `price_bps: i128`, `side_yes: bool`, `executed_at: u64` | Emitted when a user executes a trade (buy or sell) |
| `position_limit_exceeded` | `market_id`, `user` | `side_yes: bool` | Emitted when a trade would result in negative shares |
| `market_resolved` | `market_id` | `resolver: BytesN<32>`, `outcome: bool`, `resolved_at: u64` | Emitted when a market is resolved with an oracle-signed outcome |
| `position_settled` | `market_id`, `user` | `payout: i128`, `settled_at: u64` | Emitted when a user's position is settled and payout is transferred |
| `oracle_signature_verified` | `market_id` | `outcome: bool`, `verified_at: u64` | Emitted when an oracle signature is verified during resolution |
| `fee_calculated` | `market_id`, `user` | `fee_amount: i128`, `available_after_fee: i128` | Emitted when a fee is calculated during withdrawal |
| `validation_failed` | `context` | `error_code: u32` | Emitted when validation fails, recording context and error code |

### Event Indexing

Off-chain indexers can efficiently filter events using the topic indices:

- **By Market**: Subscribe to events with `market_id` topic to track all activity in a specific market
- **By User**: Subscribe to events with `user` topic to track all activity for a specific user
- **By Trade**: Listen for `trade_executed` to capture all trades with quantity, price, and side information



Next.js 16 app for prediction-market UI (mock data + Freighter wallet stub).

```bash
pnpm install
pnpm dev          # http://localhost:3002
pnpm build:web
```

> **Freighter wallet integration:** See [`docs/freighter-integration-guide.md`](docs/freighter-integration-guide.md)
> for setup instructions, transaction signing flow, ScVal helpers, and
> troubleshooting — including [network mismatch errors](docs/freighter-integration-guide.md#network-mismatch-errors-issue-587).

## Getting Started

### Prerequisites

- **Rust toolchain** (stable, with `wasm32-unknown-unknown` target)
- **Stellar CLI** (v21.4.0+) - Install from [stellar.org/docs/tools/cli](https://developers.stellar.org/docs/tools/cli)
- **Node 20+** and **pnpm 8+** (for web app and scripts)

```bash
# Install Rust and add WASM target
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup target add wasm32-unknown-unknown

# Install Stellar CLI (macOS/Linux)
# See https://developers.stellar.org/docs/tools/cli for other platforms
curl -L https://github.com/stellar/stellar-cli/releases/download/v21.4.0/stellar-cli-21.4.0-x86_64-unknown-linux-gnu.tar.gz | tar xz
sudo mv stellar /usr/local/bin/

# Verify installation
stellar --version
```

### Building Contracts

**All contract builds use the canonical command: `stellar contract build`.**

This is the single source of truth across Makefile, CI, and deployment scripts to ensure byte-for-byte identical WASM artifacts. The output path is always:
```
target/wasm32v1-none/release/<contract-name>.wasm
```

```bash
# Prerequisites: Rust toolchain, Soroban CLI
cd contracts/market && cargo build
cd ../treasury && cargo build
cd ../outcome-token && cargo build
cd ../resolution && cargo build
```

### Panic Strategy (Soroban Contract Builds)

The workspace `[profile.release]` (`Cargo.toml`) sets `panic = "abort"`. WASM
has no stack-unwinding support, so a panicking contract call must abort
(trap the VM) rather than unwind — this is required for `wasm32v1-none`
output and also keeps release binaries smaller.

This only applies to `--release` builds — the same profile `stellar contract
build` and the deploy scripts use. The `dev`/`test` profiles that `cargo
test`/`cargo check` build with still unwind by default, which is why a few
integration tests (e.g. `tests/close_market_test.rs`) can use
`std::panic::catch_unwind` to assert a call panics; that pattern only works
against the host-run test binary, not a deployed (release) WASM contract.

Smoke-test that a contract's release build still aborts on panic (useful
after touching a crate's `Cargo.toml` or the workspace profile):

```bash
cd contracts/market
RUSTFLAGS="-C panic=abort" cargo build --release --target wasm32v1-none
```

`RUSTFLAGS` is redundant with the workspace profile setting here — it's just
an explicit way to confirm the setting is actually taking effect for a
specific crate/target combination.

### Cargo Feature Flags

The Market contract supports optional features via Cargo feature flags. These features control compilation of optional modules and dependencies.

#### oracle-adapter Feature

The `oracle-adapter` feature enables the oracle adapter module (`contracts/market/src/oracle_adapter.rs`), which provides:

- `OracleAdapter` trait for abstracting over different oracle providers
- `ReflectorAdapter` implementation for the Reflector on-chain oracle
- `PythAdapter` stub for future Pyth Network integration
- `AnyAdapter` enum for runtime dispatch between adapter types

**Status:** Not enabled by default. The feature is gated because the mainnet switch for oracle adapters is not yet implemented (see issue #139).

**Build with oracle-adapter:**
```bash
cd contracts/market
cargo build --features oracle-adapter
```

**Build without oracle-adapter (default):**
```bash
cd contracts/market
cargo build
# or explicitly
cargo build --no-default-features
```

**When to use:**
- **With feature:** When developing or testing oracle adapter functionality, or when the mainnet switch is implemented
- **Without feature:** For standard market contract deployment using the existing Ed25519 oracle verification path

**Documentation:** See [`docs/adr-001-oracle-adapter.md`](docs/adr-001-oracle-adapter.md) for the complete design rationale, implementation details, and comparison of Reflector vs Pyth oracles.

### Workspace compile check

CI runs `cargo check --workspace --all-targets` in one job (`.github/workflows/ci.yml`) so a break in any single crate (`contracts/market`, `contracts/treasury`, `contracts/resolution`, `contracts/outcome-token`) fails the build immediately, even if that crate isn't otherwise touched by the PR. Run it locally before pushing:

```bash
cargo check --workspace --all-targets
```

### Contributor issues

Generate **375** onboarding issues (125 per repo) — see [`scripts/issues/README.md`](scripts/issues/README.md).

```bash
pnpm issues:generate
pnpm issues:publish   # requires gh auth
```

## Deployment

All deployment scripts use the canonical `stellar contract build` command to ensure artifact consistency.

### deploy-testnet.sh

Builds and deploys the contract to Stellar testnet using the unified build toolchain.

**What it does:**
1. Builds the contract using `stellar contract build` (same as Makefile and CI)
2. Locates the WASM artifact at `target/wasm32v1-none/release/*.wasm`
3. Deploys via `stellar contract deploy --wasm <path> --network testnet`
4. Outputs the contract ID for downstream use

```bash
# Set credentials
export TESTNET_SECRET_KEY="S..."

# Deploy to testnet (uses stellar contract build internally)
bash scripts/deploy-testnet.sh
```

**Environment variables:**
- `TESTNET_SECRET_KEY` (required) - Funded testnet account secret key
- `SOROBAN_NETWORK` (optional) - Network name (default: `testnet`)
- `CONTRACT_DIR` (optional) - Contract to build/deploy (default: `contracts/market`)
- `WASM_PATH` (optional) - Explicit WASM path override

### deploy.sh

Generic deployment script for any configured network.

```bash
# Deploy to testnet
bash scripts/deploy.sh
```

> Requires Stellar CLI and a funded account. Set `SOROBAN_NETWORK` and `SOROBAN_ACCOUNT` env vars before running.

### Testnet contract registry

[`deployments/testnet.json`](deployments/testnet.json) (schema documented in [`deployments/README.md`](deployments/README.md)) is the single source of truth for testnet contract IDs, network passphrase, and RPC URL. After deploying a contract, record its ID there so `apps/web` and the scripts below can pick it up. Until a real deploy happens, `contractId` fields are empty-string placeholders.

### Testnet smoke test

`scripts/testnet-smoke.sh` performs a **read-only, simulate-only** invocation (`stellar contract invoke --send=no`) against a deployed Market contract on testnet, to confirm it's reachable — no signing or secret key is required.

```bash
pnpm testnet:smoke
# or
bash scripts/testnet-smoke.sh
```

**What it needs:**
- The `stellar` CLI on PATH
- A market contract ID, resolved from (in order): the `MARKET_CONTRACT_ID` env var, or `.contracts.market.contractId` in `deployments/testnet.json`
- RPC URL / network passphrase, resolved from `SOROBAN_RPC_URL` / `NETWORK_PASSPHRASE` env vars, else the registry file, else the default Stellar testnet values (`https://soroban-testnet.stellar.org`, `Test SDF Network ; September 2015`)

If no contract ID is configured, or the `stellar` CLI isn't installed, the script prints a message and exits `0` (guard mode) instead of failing — it's safe to run on a fresh checkout before any testnet deployment exists.

> **Freighter is not needed here.** Freighter (the browser wallet) is only required for *signed* testnet interactions from the web app; this script never signs or submits a transaction.

### Build Verification

To verify your local WASM matches what CI produces, compare hashes:

```bash
# Build locally
cd contracts/market
stellar contract build

# Compute and verify hash
bash ../../scripts/verify-wasm-hash.sh contracts/market

# Or use the Makefile target
make verify
```

The script outputs the SHA256 hash of the WASM artifact. Compare this with:
- CI build artifacts (download from GitHub Actions)
- Builds from other developers
- Previously deployed contract hashes

Identical hashes confirm the build is reproducible across environments.

### Why Build Consistency Matters

**Artifact mismatch risks:**
- ❌ Local testing with one WASM, deploying another
- ❌ CI tests passing but deployed contract failing
- ❌ Inability to reproduce production builds

**With unified `stellar contract build`:**
- ✅ Same WASM locally, in CI, and deployed
- ✅ Reproducible builds across environments
- ✅ Confidence that tested code is deployed code

## Development

### Build System

**Unified Build Command**: All contracts use `stellar contract build` as the canonical build command.

This ensures:
- ✅ Identical artifacts across local builds, CI, and deployments
- ✅ Optimized WASM for Soroban runtime
- ✅ No drift between development and production builds

```bash
# Build any contract
cd contracts/market
stellar contract build

# Or use the Makefile convenience target
make build
```

The Makefile, CI workflow (`.github/workflows/ci.yml`), and deployment scripts (`scripts/deploy-testnet.sh`) all use this same command to guarantee artifact consistency.

### WASM Artifact Path

All builds output to:
```
target/wasm32v1-none/release/<contract-name>.wasm
```

Example artifacts:
- `vatix_market_contract.wasm`
- `vatix_treasury_contract.wasm`
- `vatix_outcome_token_contract.wasm`
- `vatix_resolution_contract.wasm`

### Regenerating contract bindings

The web app consumes auto-generated TypeScript bindings for each contract, committed under [`apps/web/lib/contracts/`](apps/web/lib/contracts/README.md). Regenerate them locally whenever a contract's public interface changes:

```bash
pnpm build:bindings
```

**Prerequisites:**
- Stellar CLI **v21+** on PATH
- Rust `wasm32-unknown-unknown` and `wasm32v1-none` targets installed

This runs `scripts/generate-bindings.ts`, which builds every contract to WASM and generates fresh TypeScript clients into `apps/web/lib/contracts/`. **Commit the resulting changes** alongside your contract change.

The `frontend` CI job regenerates bindings on every push/PR and fails with `git diff --exit-code` if the committed output under `apps/web/lib/contracts/` differs from what was just generated — so stale bindings will block CI until you run `pnpm build:bindings` and commit the diff.

## Scripts

The `scripts/` directory contains utility scripts for deployment, invocation, and contributor issue generation. Full documentation is in [`scripts/issues/README.md`](scripts/issues/README.md).

### invoke-example.sh

Smoke-tests a deployed contract by invoking one of its functions via the Soroban CLI. Used in CI to verify that the contract binary is callable after deployment.

```bash
CONTRACT_ID=your_contract_id bash scripts/invoke-example.sh
```

> **Note**: Currently an echo guard. Replace with a real `stellar contract invoke` call once the contract is deployed to a target network — see the TODO comment in the script.

---

## Contract Makefile

The `contracts/market/Makefile` provides convenience targets for day-to-day contract work.

| Target  | Description                                          |
|---------|------------------------------------------------------|
| `build` | **Canonical build**: Compiles using `stellar contract build` to produce optimized WASM |
| `test`  | Run all unit and integration tests (depends on `build`) |
| `fmt`   | Format all Rust source with `cargo fmt --all`        |
| `clean` | Remove build artefacts via `cargo clean`             |

```bash
# From the repo root
cd contracts/market

make           # default — builds WASM using stellar contract build
make test      # build then run the full test suite
make fmt       # auto-format source files
make clean     # wipe target/ directory
```

### Build Consistency

The `build` target uses `stellar contract build`, which is the **same command** used by:
- CI pipeline (`.github/workflows/ci.yml`)
- Deployment scripts (`scripts/deploy-testnet.sh`)
- TypeScript bindings generation (`scripts/generate-bindings.ts`)

This unified approach prevents artifact mismatches and ensures the WASM built locally is byte-for-byte identical to what's deployed and tested in CI.

## Clippy Lints

[Clippy](https://doc.rust-lang.org/clippy/) is Rust's official linter and is enforced in CI. All warnings are treated as hard errors via `-D warnings`, so the build fails if any lint fires.

```bash
# Run from the repo root (checks every crate and target, same as CI)
cargo clippy --workspace --all-targets -- -D warnings
```

To suppress a lint where it is intentionally acceptable, add a targeted attribute in the source rather than weakening the global flag:

```rust
#[allow(clippy::lint_name)]
fn my_function() { ... }
```

The CI step is defined in `.github/workflows/ci.yml` and runs automatically on every push and pull request.

## Formatting

`rustfmt` is enforced workspace-wide in CI with `cargo fmt --all -- --check`.
Rules live in the repo-root `rustfmt.toml`; run `cargo fmt --all` before pushing.

## Property Test Snapshots Policy (#766)

Property test snapshots and regression seeds (`test_snapshots/`, `property_locked_collateral*`) are uncommitted by default per `.gitignore` rules to keep the repository clean.
To regenerate or run property test invariants locally:

```bash
cargo test --test proptest_locked_invariant
```

## Security

Smart contract security is critical. All contracts will undergo:
- Extensive unit testing
- Integration testing
- External audits before mainnet deployment

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for workspace layout, Soroban contract
patterns, and the build/lint/test commands to run before opening a PR. For
broader project information, check out
[vatix-docs](https://github.com/vatix-protocol/vatix-docs).

## License

MIT License

---

Part of the [Vatix Protocol](https://github.com/vatix-protocol)

## Handsoff notes

<!-- handsoff-issue-855 -->
- #855: Market: oracle adapter ADR-001

<!-- handsoff-issue-856 -->
- #856: Market: resolve gated by resolution finalize

<!-- handsoff-issue-860 -->
- #860: Market: events-reference vs events.rs
<!-- handsoff-issue-863 -->
- #863: Treasury: collect_fee authorization
<!-- handsoff-issue-869 -->
- #869: Resolution: dispute window lifecycle

<!-- handsoff-issue-894 -->
- #894: Integration: create→deposit→trade→resolve→settle

<!-- handsoff-issue-934 -->
- #934: Stellar Wave label policy

<!-- handsoff-issue-935 -->
- #935: Freighter claim checklist

<!-- handsoff-issue-962 -->
- #962: End-to-end localnet market lifecycle proof

<!-- handsoff-issue-874 -->
- #874: ADR-002 protocol-wide collateral enforced

<!-- handsoff-issue-871 -->
- #871: Resolution: unauthorized finalize no state change

<!-- handsoff-issue-872 -->
- #872: Cross-contract call graph auth tests

<!-- handsoff-issue-873 -->
- #873: AUTH_TABLE 100% coverage + CI

<!-- handsoff-issue-879 -->
- #879: CEI audit findings remediated

<!-- handsoff-issue-848 -->
- #848: Market: create with metadata URI validation/caps

<!-- handsoff-issue-878 -->
- #878: Storage migration rollback procedures

<!-- handsoff-issue-890 -->
- #890: Collect fee callback fully implemented

<!-- handsoff-issue-952 -->
- #952: Close market emits indexer events

<!-- handsoff-issue-953 -->
- #953: Resolution challenge bond lock/unlock

<!-- handsoff-issue-954 -->
- #954: Market creation emits MarketCreated fields complete

<!-- handsoff-issue-955 -->
- #955: Settle emits events once only

<!-- handsoff-issue-1042 -->
- #1042: Market contract: oracle_adapter has no test asserting the disabled-adapter path fails closed

<!-- handsoff-issue-1089 -->
- #1089: Settlement eligibility rejects non-`Resolved` market statuses (including `Canceled`). Enforced by `validate_settlement_eligibility` in `contracts/market/src/settlement.rs` (returns `ContractError::MarketNotResolved` unless `market.status == MarketStatus::Resolved`), and covered by `test_validate_settlement_not_resolved` and `test_validate_settlement_rejects_canceled_market` in the same file.

<!-- handsoff-issue-1088 -->
- #1088: `calculate_payout` always returns 0 for the losing side of a position. `contracts/market/src/settlement.rs::calculate_payout` returns `position.yes_shares` when the outcome is YES and `position.no_shares` when it is NO, so the non-winning share field (left at 0 for a one-sided position) naturally yields a zero payout; covered directly by `test_losing_shares_pay_zero` in the same file.

<!-- handsoff-issue-1087 -->
- #1087: `compute_settlement`'s no-winner refund path. In `contracts/market/src/settlement.rs::compute_settlement`, when a market is `Resolved` but `market.result` is `None`, the position is refunded its full deposited collateral instead of running the win/lose payout calculation. Covered by `test_execute_settlement_no_winner_refunds_deposited` and `test_settle_position_refunds_collateral_for_no_winner` in the same file.

<!-- handsoff-issue-1086 -->
- #1086: `validate_payout` is wired into the settlement path, not dead code. `contracts/market/src/settlement.rs::compute_settlement` calls `validate_payout(payout)?` at line 109 (immediately after computing `payout`), rejecting any negative payout before a position is marked settled. Directly unit-tested by `test_validate_payout_valid` and `test_validate_payout_invalid` in the same file.

<!-- handsoff-issue-1224 -->
- #1224: Add a regression test for transfer_admin in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1225 -->
- #1225: Add a regression test for add_market in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1226 -->
- #1226: Add a regression test for remove_market in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1227 -->
- #1227: Add a regression test for set_market_contract in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1256 -->
- #1256: Add a regression test for has_fee_waiver in contracts/market/src/fee_waiver.rs

<!-- handsoff-issue-1257 -->
- #1257: Add a regression test for prop_available_non_negative in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1258 -->
- #1258: Add a regression test for prop_fee_rounding_never_overflows_or_exceeds_amount in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1259 -->
- #1259: Add a regression test for prop_fee_rounding_near_zero_amount in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1212 -->
- #1212: Add a regression test for prop_withdraw_preserves_locked_invariant in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1213 -->
- #1213: Add a regression test for prop_deposit_withdraw_sequence_never_underflows in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1214 -->
- #1214: Add a regression test for prop_fee_on_top_boundary_is_exact in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1215 -->
- #1215: Add a regression test for withdrawn_collateral_cannot_back_new_trades in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1216 -->
- #1216: Add a regression test for repeated_round_trips_at_max_fee_stay_non_negative in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1217 -->
- #1217: Add a regression test for validate_collateral_token in contracts/market/src/validation.rs

<!-- handsoff-issue-1218 -->
- #1218: Add a regression test for validate_fee_rate_bps in contracts/market/src/validation.rs

<!-- handsoff-issue-1219 -->
- #1219: Add a regression test for validate_fee_waiver_account in contracts/market/src/validation.rs

<!-- handsoff-issue-1228 -->
- #1228: Add a regression test for distribute_fees in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1229 -->
- #1229: Add a regression test for is_authorized_market in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1230 -->
- #1230: Add a regression test for list_markets in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1231 -->
- #1231: Add a regression test for arbitrate_uphold_proposer in contracts/resolution/src/lib.rs

<!-- handsoff-issue-1220 -->
- #1220: Add a regression test for verify_via_reflector in contracts/market/src/oracle.rs

<!-- handsoff-issue-1222 -->
- #1222: Add a regression test for get_authorized_markets in contracts/treasury/src/storage.rs

<!-- handsoff-issue-1223 -->
- #1223: Add a regression test for collect_fee in contracts/treasury/src/lib.rs

<!-- handsoff-issue-1240 -->
- #1240: Add a regression test for check_protocol_collateral in contracts/market/src/positions.rs

<!-- handsoff-issue-1241 -->
- #1241: Add a regression test for transfer_position in contracts/market/src/positions.rs

<!-- handsoff-issue-1242 -->
- #1242: Add a regression test for update_position in contracts/market/src/positions.rs

<!-- handsoff-issue-1243 -->
- #1243: Add a regression test for prop_locked_collateral_zero_shares_is_zero in contracts/market/src/positions.rs

<!-- handsoff-issue-1248 -->
- #1248: Add a regression test for emit_large_withdraw in contracts/market/src/events.rs

<!-- handsoff-issue-1249 -->
- #1249: Add a regression test for emit_market_canceled in contracts/market/src/events.rs

<!-- handsoff-issue-1250 -->
- #1250: Add a regression test for emit_market_reopened in contracts/market/src/events.rs

<!-- handsoff-issue-1251 -->
- #1251: Add a regression test for emit_oracle_signature_verified in contracts/market/src/events.rs

<!-- handsoff-issue-1252 -->
- #1252: Add a regression test for emit_oracle_adapter_configured in contracts/market/src/events.rs

<!-- handsoff-issue-1253 -->
- #1253: Add a regression test for emit_fee_waiver_removed in contracts/market/src/events.rs

<!-- handsoff-issue-1254 -->
- #1254: Add a regression test for acquire in contracts/market/src/deposit.rs

<!-- handsoff-issue-1255 -->
- #1255: Add a regression test for remove_fee_waiver in contracts/market/src/fee_waiver.rs

<!-- handsoff-issue-1236 -->
- #1236: Add a regression test for burn_settled_outcome_tokens in contracts/market/src/settlement.rs

<!-- handsoff-issue-1237 -->
- #1237: Add a regression test for settle_position in contracts/market/src/settlement.rs

<!-- handsoff-issue-1238 -->
- #1238: Add a regression test for setup_resolved_market in contracts/market/src/settlement.rs

<!-- handsoff-issue-1239 -->
- #1239: Add a regression test for calculate_locked_collateral in contracts/market/src/positions.rs

<!-- handsoff-issue-1244 -->
- #1244: Add a regression test for prop_locked_collateral_hedged_is_zero in contracts/market/src/positions.rs

<!-- handsoff-issue-1245 -->
- #1245: Add a regression test for prop_locked_symmetric_at_midpoint in contracts/market/src/positions.rs

<!-- handsoff-issue-1246 -->
- #1246: Add a regression test for emit_collateral_deposited in contracts/market/src/events.rs

<!-- handsoff-issue-1247 -->
- #1247: Add a regression test for emit_collateral_withdrawn in contracts/market/src/events.rs

<!-- handsoff-issue-1260 -->
- #1260: Add a regression test for prop_fee_rounding_near_max_amount in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1261 -->
- #1261: Add a regression test for prop_fee_rounding_max_bps_equals_amount in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1262 -->
- #1262: Add a regression test for prop_fee_rounding_zero_bps_is_always_zero in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1263 -->
- #1263: Add a regression test for prop_waived_user_withdraws_full_available_fee_free in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1264 -->
- #1264: Add a regression test for waived_user_withdraws_full_available_balance_deterministic in contracts/market/src/withdraw_fuzz.rs

<!-- handsoff-issue-1265 -->
- #1265: Add a regression test for validate_collateral_amount in contracts/market/src/validation.rs

<!-- handsoff-issue-1266 -->
- #1266: Add a regression test for validate_cancelable in contracts/market/src/validation.rs

<!-- handsoff-issue-1267 -->
- #1267: Add a regression test for calculate_fee in contracts/market/src/validation.rs

<!-- handsoff-issue-1268 -->
- #1268: Add a regression test for require_initialized in contracts/market/src/validation.rs

<!-- handsoff-issue-1269 -->
- #1269: Add a regression test for require_emergency_mode_allows in contracts/market/src/validation.rs

<!-- handsoff-issue-1270 -->
- #1270: Add a regression test for verify_oracle_signature_v2 in contracts/market/src/oracle.rs

<!-- handsoff-issue-1271 -->
- #1271: Add a regression test for validate_oracle_authorization in contracts/market/src/oracle.rs

<!-- handsoff-issue-1296 -->
- #1296: Add a regression test for assert_deposits_not_paused in contracts/treasury/src/storage.rs

<!-- handsoff-issue-1477 -->
- #1477: Hold assert_position_token_parity in contracts/market/src/reconciliation.rs to its documented behavior

<!-- handsoff-issue-1479 -->
- #1479: Hold is_money_path in contracts/market/src/lib.rs to its documented behavior

<!-- handsoff-issue-1480 -->
- #1480: Hold set_outcome_token in contracts/market/src/lib.rs to its documented behavior

<!-- handsoff-issue-1469 -->
- #1469: Hold export_oracle_test_vector in contracts/market/src/oracle.rs to its documented behavior

<!-- handsoff-issue-1470 -->
- #1470: Hold sign in contracts/market/src/oracle.rs to its documented behavior

<!-- handsoff-issue-1471 -->
- #1471: Hold pyth_enabled_returns_unauthorized_oracle in contracts/market/src/oracle.rs to its documented behavior

<!-- handsoff-issue-1472 -->
- #1472: Hold get_collateral_balance in contracts/market/src/storage.rs to its documented behavior

<!-- handsoff-issue-1473 -->
- #1473: Hold get_market_adapter_config in contracts/market/src/storage.rs to its documented behavior

<!-- handsoff-issue-1474 -->
- #1474: Hold get_fee_waivers in contracts/market/src/storage.rs to its documented behavior

<!-- handsoff-issue-1475 -->
- #1475: Hold set_fee_cap_bps in contracts/market/src/storage.rs to its documented behavior

<!-- handsoff-issue-1476 -->
- #1476: Hold has_oracle_adapters in contracts/market/src/storage.rs to its documented behavior

<!-- handsoff-issue-1449 -->
- #1449: Hold prop_waived_user_withdraws_full_available_fee_free in contracts/market/src/withdraw_fuzz.rs to its documented behavior

<!-- handsoff-issue-1481 -->
- #1481: Hold initialize in contracts/market/src/lib.rs to its documented behavior

<!-- handsoff-issue-1482 -->
- #1482: Hold get_fee_waiver in contracts/market/src/lib.rs to its documented behavior

<!-- handsoff-issue-1483 -->
- #1483: Hold pause in contracts/outcome-token/src/lib.rs to its documented behavior
