# Gap 0032 — `OrderStateMachine` quantity-only replace, missing GTT/OCO/AMO states, and `BracketOrder` partial-fill rejection

- **Status**: open (2026-12-30)
- **Plan**: [`0008`](../plans/0008-unified-oms-lifecycle-margin-settlement-and-repository-api.md) (root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md))
- **Target Scope**: `tantra-ledger/crates/tantra-ledger/src/oms/{mod,bracket}.rs`, `src/repository.rs`

## What's stubbed or hardcoded

1. `OrderStateMachine::request_replace` (`src/oms/mod.rs:1244-1262`) and `OrderEvent::ReplaceRequested` (`line 403`) accept only `new_quantity: Quantity`—price, trigger price, order type, disclosed quantity, and TIF modifications cannot be recorded. `OrderEntry` (`src/oms/mod.rs:341-354`) omits `instrument`, `side`, `order_type`, `price`, `trigger_price`, `product`, `variety`, and `algo_id`, and `repository::OrderRecord` (`src/repository.rs:60-76`) omits `product`, `variety`, and `trigger_price`.
2. `OrderStateMachine` has no GTT/Forever (`PendingTrigger` -> `Triggered`), two-leg OCO sibling-cancel coupling, Cover Order, or `AmoScheduled` states.
3. `BracketOrder::on_entry_fill` (`src/oms/bracket.rs:235-241`) errors whenever `fill.quantity != self.entry.quantity`, rejecting real exchange partial entry fills, and `OrderStateMachine::snapshot()` (`src/oms/mod.rs:996,1164`) hardcodes `open_brackets: Vec::new()`.

## Why

Initial OMS work focused on single-fill paper limit/market orders and standalone `BracketOrder` unit models before live multi-fill execution and GTT/Super Order endpoints (`C4`–`C5`) were specified.

## How to close it

1. Enrich `OrderEntry` and `OrderRecord` with full canonical order metadata and extend `request_replace`/`replace_acked`/`replace_rejected` to apply and roll back full `ModifyRequest` deltas.
2. Add `AmoScheduled`, `PendingTrigger`, and `Triggered` states plus OCO sibling linking in `OrderStateMachine`.
3. Support incremental partial entry fills on `BracketOrder` (proportionally arming stop/target quantities) and persist active brackets inside `OrderStateMachine` snapshots (`make prod`).
