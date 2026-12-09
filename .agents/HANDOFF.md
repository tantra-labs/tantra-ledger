# HANDOFF — tantra-ledger

**Status**: **Wave 1 provider-side COMPLETE (2026-12-09)** — gap `0015` closed (`6083a3b`); provider/additive slices landed for gaps `0016`, `0018`–`0022`, `0025`–`0027` and Plan `0026` Ph 0.3/1.1/1.3c; `uuid` `"v4"` dropped so `wasm32-unknown-unknown` is clean.
**Repo**: `tantra-ledger` · **Branch**: `main`

## Phase / Slice Status

- **Wave 1 (2026-12-09)**:
  - **Closed**: `0015` (`6083a3b`, side-blind `apply_fill` removed; `AccountState::apply_position_fill`).
  - **Provider-done, consumer-pending (`tantra-runtime` `0058` / `0056`, `tantra-ffi`, `tantra-core` `0017`)**: `0016` (`225b452`, `bc95711`, `faf6777` `OrderEntry::restore` + replace lifecycle; field locking awaits `oms_restore.rs`), `0018` (`4a38652`, `faf6777` short open/cover + `try_from_money_legs`; field locking awaits `engine.rs`/`portfolio.rs`), `0019` (`30e91d9` event logs/snapshots + versioning), `0020` (`d9ceaf0`, `383f2e1` IST dates + `LotClassification`; sentinel `entry_date` removal blocked on `tantra-ffi`), `0021` (`81ea0bf`, `2151e65` split/bonus/demerger rounding; total-basis `Money` blocked on `tantra-core` `0017`), `0022` (`7cee8c5`, `205186c` bounded state + rollover hooks), `0025` (`2140bed` signed concentration/books), `0026` (`1ea985d` cash-flow MPO serde + `SpecCalendar`; `tantra-ffi` binding pending), `0027` (`3cfa93f`, `18fb197` discrete lot rebalancer + SIP simulator; consumer schedule wiring pending).
  - **Plan `0026` retargets**: `ae147a0` (Ph 0.3 statutory re-export from `tantra-core`), `1d591a1` (`tantra-market-compute`), `196617f` (`tantra-research`); dropped `uuid` `"v4"` feature for `wasm32` compatibility.
- **Plan `0007` (2026-11-28, collapsed)**: `ebe0c4f` `GroupBounds` + `concentration` delta, `95e7f15` `multi_period_cashflow_optimize`, `fe0d650` `xirr`/`xnpv`/`twrr_series`.

## Decisions & Discoveries

- `AllocationError` and `MetricsError` are matched exhaustively in `tantra-agent-mcp` / `tantra-runtime-api-rest`: never add variants (`XirrError` / `AllocationError::InvalidArgument` used instead).
- Locking `pub` fields on `OrderEntry` (`0016`) and `Transaction` (`0018`) and removing `HeldPosition::new` sentinel `entry_date` (`0020`) are intentionally deferred until Wave 3/4 consumers (`tantra-runtime` `0058`, `tantra-ffi`) migrate.

## Immediate Next Step

- **Wave 3 (`tantra-runtime` `0058`, `0056`) & Wave 4 (`tantra-ffi`)**: Migrate `oms_restore.rs`, `backtest/src/engine.rs`, `actors/src/portfolio.rs`, `tantra-ffi-py/src/{position,research}.rs`; wire event/snapshot persistence, rollover hooks, signed books, and `LotSipSession`s. Then privatize `OrderEntry`/`Transaction` fields, retire Plan `0006` R1 `OrderRecord`/`JournalTransaction` in `repository.rs`, and close gaps `0016`, `0018`–`0022`, `0025`–`0027`.

## Operating Invariants

- Canonical profile `prod`: `cargo build/check/test --profile prod`.
- Tests live in `tests/` parallel to `src/`; no in-file `#[test]` blocks (`#[cfg(test)]`).
- Zero-I/O, zero floats (`rust_decimal::Decimal`), caller-injected timestamps (`now: DateTime<Utc>`), deterministic IDs (`uuid` without `v4`).
- `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `cargo test --workspace --profile prod`, and `cargo check -p tantra-ledger --target wasm32-unknown-unknown --profile prod` green.
