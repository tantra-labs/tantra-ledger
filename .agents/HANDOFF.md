# HANDOFF — tantra-ledger

**Status** (2026-12-28): two open gaps (`0028`, `0030`). Wave 1 gaps `0015`–`0027` are closed (records: git history and `docs/gaps/README.md` used-number list).
**Repo**: `tantra-ledger` · **Branch**: `main`

## Phase / Slice Status

- **Open**: `0028` (non-India statutory fee schedules: US, UK, JP), `0030` (effective-dated `ChargeSchedule`, retire legacy floor-rounded `TaxCalculator` methods).
- Done (git history): private `OrderEntry`/`Transaction` (`4fdcc5e`), exact demerger basis via `TaxLot::basis_of` (`c19ae7e`), discrete lot rebalancer + SIP simulator (`3cfa93f`, `18fb197`; used by `tantra-runtime` `POST /portfolios/{id}/rebalance`), plan 0007 allocation/XIRR.

## Decisions & Discoveries

- `AllocationError` and `MetricsError` are matched exhaustively in `tantra-agent-mcp` / `tantra-runtime`: never add variants (`XirrError` / `AllocationError::InvalidArgument` used instead).
- `tantra-ledger-journal` (L1) depends on `tantra-market-finance` for segment tables: a known DAG smell, tracked with gap `0030`.

## Immediate Next Step

- None scheduled ahead of root plan 0027; pick `0030` before `0028` (India first).

## Operating Invariants

- Canonical profile `prod`: `cargo build/check/test --profile prod`.
- Tests live in `tests/` parallel to `src/`; no in-file `#[test]` blocks (`#[cfg(test)]`).
- Zero-I/O, zero floats (`rust_decimal::Decimal`), caller-injected timestamps (`now: DateTime<Utc>`), deterministic IDs (`uuid` without `v4`).
- `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `cargo test --workspace --profile prod`, and `cargo check -p tantra-ledger --target wasm32-unknown-unknown --profile prod` green.
