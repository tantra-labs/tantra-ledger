# 0022 — Unbounded per-process maps; no eviction or end-of-day rollover

**Status**: open (ledger side done; awaits runtime rollover/adoption)
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: design-flaw · **Severity**: medium
**Plan**: [0006](../plans/0006-design-review-2026-11.md)

## What's stubbed or hardcoded

- `crates/tantra-ledger-oms/src/lib.rs:290-300` — `orders: BTreeMap<ClientOrderId, OrderEntry>` retains terminal orders forever (the idempotency set is the order table); `all_order_ids()` clones the whole key set; `snapshot()` is O(n) per call and filters the full map twice (`:~390`).
- `crates/tantra-ledger-journal/src/lib.rs:150-154` — `transactions: Vec<Transaction>` grows forever; `AccountState.lots` (`crates/tantra-ledger-portfolio/src/lib.rs:893`) never compacts exhausted lots (they are only filtered at projection, `crates/tantra-ledger/src/repository.rs:229`).
- `crates/tantra-ledger-performance/src/store.rs:31-37` — four `HashMap`s with no cap.

## Why

A long-running algo grows without bound (`.agents/rules/scalability-and-concurrency.md` §3, bounded memory), and `snapshot()` on the hot path degrades linearly with order count.

## How to close it

1. Maintain OMS snapshot counters incrementally in the state machine instead of recomputing.
2. Add `archive_terminal(before: DateTime<Utc>) -> Vec<OrderEntry>` returning evicted entries for the persistence layer, while keeping a bounded recent-id ring/Bloom filter for idempotency.
3. Add `AccountState::compact_exhausted_lots()`.
4. Cap or evict the `performance::store` maps.
5. Document the daily rollover contract (what is archived, what idempotency window is retained).

**Verification**: proptest "incremental counters == recomputed counters"; eviction test showing idempotency holds for the recent window. Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test -p tantra-ledger-oms --profile prod`, `make prod`.

## Related

- [0019](0019-event-log-and-snapshots.md) (archived entries flow to the event log), 0017 (closed `8e7c7c9`: bounded per-order exec-id sets); root gap 0020 (day rollover).

## Progress

- Done: items 1, 2, 3, 5 (code now in `crates/tantra-ledger/src/oms/mod.rs` and `src/portfolio.rs`; tests in `tests/oms_bounded_state_tests.rs`).
  - `snapshot()` reads incrementally maintained counters (`recompute_snapshot()` is the O(n) verification hook).
  - `OrderStateMachine::archive_terminal(before)` evicts terminal orders with `updated_at < before`, with a bounded FIFO idempotency window (`with_idempotency_window`, default 100_000). Rollover contract is documented on the method. The window is NOT persisted (no snapshot version bump): after `restore` it is empty.
  - `AccountState::compact_exhausted_lots()` implemented.
- Done: item 4 (additive; defaults unchanged = unbounded).
  - `performance::store::JournalStore::with_limits(StoreLimits { max_accounts, max_annotations, max_notes, max_closed_trades })`; new keys into a full collection fail closed with `StoreError::CapacityExceeded { collection, limit }` (replacing an existing key is allowed). `try_set_closed_trade` is the fallible setter; the legacy infallible `set_closed_trade` rejects at the cap and counts in `rejected_closed_trades()`. Rollover hooks: `archive_closed_trades_before(NaiveDate) -> Vec<ClosedTrade>`, `archive_notes_before(NaiveDate) -> Vec<JournalNote>`; annotations are removed via `remove_annotation`.
  - `journal::DoubleEntryLedger::with_max_transactions(n)`: `post` fails closed with `LedgerError::CapacityExceeded { limit }` (atomic, duplicate-id check first). No in-place eviction: balances are a projection of the transaction log, so evicting would break `to_snapshot`/`restore`; rollover = `to_snapshot()`, persist, start a new ledger.
  - Tests: `tests/performance_store_bounded_tests.rs`, `tests/journal_bounded_tests.rs` (cap-never-exceeded proptests).
- Runtime adoption (2026-12-21, `tantra-runtime` gap 0058 d): bounded `DoubleEntryLedger` with rollover, `archive_terminal` at day end and `JournalStore::with_limits` are in place, persisted to `day_end_archives`.
- Remaining (runtime): `LiveExecution` now starts the actors and the day-end job, but no binary configures it (`tantra-runtime` 0053); `archive_closed_trades_before` / `archive_notes_before` wait for a persistent performance journal (`tantra-runtime` 0058 d); the OMS idempotency window is not re-seeded after `restore`.
