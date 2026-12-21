# 0019 — Aggregate state is not serializable or replayable: no event log, no snapshots

**Status**: open
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: deployment · **Severity**: high
**Plan**: [0006](../plans/0006-design-review-2026-11.md)

## What's stubbed or hardcoded

- `OrderStateMachine` (`crates/tantra-ledger-oms/src/lib.rs:290`, `#[derive(Debug, Clone)]` only), `OrderEntry` (no serde), `DoubleEntryLedger` (`crates/tantra-ledger-journal/src/lib.rs:150`, no serde), `AccountState`/`PortfolioState` (`crates/tantra-ledger-portfolio/src/lib.rs:875-893`, `Debug, Clone` only), `DematHoldings`, `ClearingCalendar`: none derive `Serialize/Deserialize`, while `TaxLot`, `Fill`, `CorporateAction`, `TradeManager`, `BracketOrder` do.
- No event log type: no `LedgerEvent`/`OrderEvent`, no `apply(event)` / `from_events(&[Event])`, no snapshot version tag.
- `crates/tantra-ledger/src/repository.rs:210-250` — repository traits are `&mut self` sync CRUD with only in-memory `HashMap` impls; the `ConcurrencyConflict` variant is declared and never produced.
- Runtime compensates ad hoc: `tantra-runtime/crates/tantra-runtime-actors/src/portfolio.rs` keeps `fills_history: Vec<(AccountState clone, ...)>` (clones the full account per fill).

## Why

`AGENTS.md` §5 requires restart-safe trading state. A pod restart loses every order, lot and ledger entry, and two replicas cannot share an account because state is not replayable from an ordered log. SEBI audit retention needs an exportable event stream (root gap 0023); deployment architecture is root plan 0022.

## How to close it

1. Define `OrderEvent`, `PortfolioEvent`, `LedgerEvent` (serde, `#[serde(tag = "type")]` plus a version) as the single source of truth.
2. Give each aggregate `apply(&mut self, &Event)`, `from_events`, `snapshot()`/`restore()` with `schema_version`.
3. Add `expected_version` to repository `save_*` for optimistic concurrency and produce `ConcurrencyConflict`.
4. Implement persistence in `tantra-runtime-persistence` against these traits (consumer work, not in this repo).

**Verification**: golden JSON event vectors in `tests/` for cross-version replay; proptest `from_events(events) == incrementally applied state`; snapshot/restore round trip. Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `make check`, targeted `cargo test -p tantra-ledger-oms --profile prod`, `make prod`.

## Related

- [0016 (closed)](README.md#closed-gaps), [0018](0018-journal-invariants-and-chart-of-accounts.md), [0014 (closed)](README.md#closed-gaps) (applied-action ids), [0022](0022-bounded-state-and-snapshots.md).
- Root plan 0022 (deployment architecture), root gap 0023 (tamper-evident audit trail). Root plan 0019 only lists unwired crates.

## Done

- **OMS** (`30e91d9`): `OrderEvent`/`OrderEntry` serde, `OrderLogRecord`, versioned `OrderBookSnapshot` (`to_snapshot`/`restore`), `OrderStateMachine::from_events`, golden `tests/golden/oms_event_log_v1.json`, proptest replay == live.
- **Journal**: `Transaction` serde (canonical string decimals), `LedgerEvent`, versioned `LedgerSnapshot` (balances are a projection), `DoubleEntryLedger::{apply, from_events, to_snapshot, restore}`.

- **Portfolio**: serde on `HeldPosition`/`AccountState`/`PortfolioState`; `PortfolioEvent`, `PortfolioState::{apply, from_events, to_snapshot, restore}` with `PortfolioBookSnapshot`; versioned `DematSnapshot` and `CalendarSnapshot`; golden `tests/golden/portfolio_event_log_v1.json`, proptest replay == live.

- **Repository versioning**: `RecordVersion`; additive `OrderRepository::{order_version, save_order_expecting}` and `AccountRepository::{account_version, save_account_expecting}` produce `ConcurrencyConflict` in the in-memory repos. Trait defaults return `DomainError::Storage` so existing external implementors (`SharedLedger`, Sqlx stores) keep compiling but cannot silently skip the check. Lots (append-only) and ledger (tx-id idempotent) are intentionally unversioned.

- **Runtime consumers** (tantra-runtime `6cc9077`): `SharedLedger` and the Sqlx stores implement `*_expecting` (cache-level; durable version column tracked in runtime gap 0057). `PortfolioActor.fills_history` now keeps one position per fill (runtime gap 0036, closed 2026-12-21).

## Remaining

1. Persist events/snapshots: `PortfolioActor` state survives a restart since 2026-12-21 (runtime gap 0036). It logs `FillReport`s, not this crate's `PortfolioEvent`, because it also rebuilds the journal and fill history from them. `LedgerSnapshot`s are stored as day-end archives. Still without a store: `OrderBookSnapshot`, and any other consumer of `PortfolioEvent` (runtime gap 0021).
2. `oms_restore.rs` rebuilds the OMS from the `orders`/`fills` tables via `register_order`; moving to `OrderStateMachine::restore` needs a persisted `OrderBookSnapshot` (`cancel_requested` cannot be recovered from the tables).
