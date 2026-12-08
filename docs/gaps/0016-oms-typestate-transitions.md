# 0016 — OMS lifecycle is runtime-checked only; mutators bypass `transition()`

**Status**: open (provider side done; awaits runtime consumers)
**Filed**: 2026-11-23 — workspace design review (root plan 0021) · **Kind**: design-flaw · **Severity**: high
**Plan**: [0006](../plans/0006-design-review-2026-11.md)

## What's stubbed or hardcoded

- `crates/tantra-ledger-oms/src/lib.rs:322-345` — the legal graph is a `matches!` over `(OrderStatus, OrderStatus)`; `process_fill` (`:455-490`) and `cancel_order` assign `entry.state` directly (`process_fill` never calls `transition`).
- `crates/tantra-ledger-oms/src/lib.rs:253-262` — `OrderEntry` has all-`pub` fields; `register_order`/`register_request_ids` accept any `initial_state` (e.g. `Filled`) and any `filled_quantity` via struct literal.
- No public API for broker ack (`PendingNew -> New`), reject, expire, amend/replace or pending-cancel; the module doc (`crates/tantra-ledger-oms/src/lib.rs:17-20`) admits `PendingCancel` was dropped. The `(PendingNew, New)` / `(New, Rejected)` / `Expired` edges are unreachable except by direct field mutation.
- `Expired -> Expired` is the only Expired edge, and nothing produces `Expired`.

## Why

Cancel-vs-fill races cannot be represented: a cancel sent while a fill is in flight returns `OrderNotActive`, and the later genuine fill is silently rejected as `OrderNotActive`, so the OMS under-counts executed quantity versus the broker. Illegal states are constructible by any caller (`entry.state = ...`), against the DDD rule (`.agents/rules/coding-and-ddd.md` §1.2).

## How to close it

1. Make `OrderEntry` fields private with read accessors.
2. Introduce typestate or a single `apply(event: OrderEvent) -> Result<Transition, OrderError>` with `OrderEvent::{Ack, Reject, Fill, CancelRequested, CancelAcked, CancelRejected, Expire, ReplaceRequested/Acked}`; drive every state change through `transition()`.
3. Add `PendingCancel` to the OMS-local lifecycle (or a `cancel_requested: bool` flag) so late fills after a cancel request are accepted.
4. Record fills after terminal-cancel for in-flight quantity as an `Overfill`/`LateFill` event instead of dropping them.

**Verification**: proptest over random event interleavings checking `filled <= target`, terminal states absorbing, and reachable-state set equals the declared graph. Gates: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test -p tantra-ledger-oms --profile prod`, `make prod`.

## Related

- 0017 (closed `8e7c7c9`: `process_fill(&FillReport)`), [0019](0019-event-log-and-snapshots.md) (`OrderEvent` is the same event type).
- Closed gap 0011 (OMS context wiring) and closed gap 0012 (bracket lifecycle) touch the same crate.

## Done

- Slice A (`5ad5967`): all mutators drive `transition()`; `expire_order`; `cancel_requested` flag; `FillOutcome::LateFill` for fills after cancel/expiry.
- Slice B: `OrderEvent` + `Transition` + `OrderStateMachine::apply` single entry point; proptest over random event interleavings (`tests/oms_event_apply_tests.rs`: `filled <= target`, terminal states absorbing, only legal edges, replayed fill ids never double-count).
- Slice C: `OrderEvent::{ReplaceRequested { new_quantity }, ReplaceAcked, ReplaceRejected}`; pending replace is a side map (state unchanged, fills still accepted), persisted in `OrderBookSnapshot.pending_replace` (`tests/oms_replace_tests.rs`).

- Slice D (provider side of (a)/(d)): `OrderEntryParts` + validated `OrderEntry::restore(parts) -> Result<OrderEntry, OrderLogError>` (positive target, `filled <= target`, state/quantity consistency, avg price iff filled, `updated_at >= created_at`, non-negative costs, bounded `exec_ids`); `OrderBookSnapshot` (versioned, serde, carries `cancel_requested` + `pending_replace`) and `OrderStateMachine::to_snapshot`/`restore` already provide the persistence shape (`tests/oms_entry_restore_tests.rs`, proptest over state/quantity pairs).

## Remaining

- **Locking is deferred until consumer migration**: public-literal construction and `pub` fields on `OrderEntry` stay as-is ("to be locked after consumer migration"). Consumers to migrate: `tantra-runtime-persistence/src/oms_restore.rs:194` (literal -> `OrderEntry::restore`), plus runtime readers of `entry.<field>`. Then privatize fields and add accessors.

- (a) Make `OrderEntry` fields private with accessors. Blocked on `tantra-runtime-persistence/src/oms_restore.rs:194` building `OrderEntry` by literal and on runtime readers; needs a validated `OrderEntry::restore(..)` constructor plus a runtime migration.
- (b) `tantra-runtime-actors/src/execution.rs` (~lines 181/205) must handle `FillOutcome::LateFill`.
- (d) `cancel_requested` and `pending_replace` persist in `OrderBookSnapshot`; the runtime must persist that snapshot (see gap 0019).
