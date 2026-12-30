# 0008 — Unified OMS Lifecycle (Modify/GTT/OCO/Bracket), Margin & Settlement Accounting, and Shared Repository API

**Status**: Proposed (2026-12-30)  
**Master Plan**: root [`0037`](../../../docs/plans/0037-systematic-categorized-api-architecture.md)  
**Target Scope**: `tantra-ledger` (`src/oms/`, `src/portfolio.rs`, `src/capital_gains.rs`, `src/journal/`, `src/sizing.rs`, `src/repository.rs`)

---

## 0. Executive Summary & Objective

Upgrade `tantra-ledger` (L1 zero-I/O, zero-clock, exact-`Decimal` Domain Heart) to model full Indian broker order lifecycles (`C4`–`C5`: price/trigger/type modifications, GTT/Forever `Single` & `Oco` triggers, AMO scheduling, partial-entry-fill brackets integrated into `OrderStateMachine`) and unify portfolio/settlement/margin/repository APIs (`C7`: SPAN/collateral/MTF ledger accounts, trade-time Demat sell blocking, retiring broken legacy `settle_trades`, signed short equity valuation, and `&self` multi-tenant repository traits).

---

## 1. Context & Gaps Covered

| Gap | Summary |
|---|---|
| [`0032`](../gaps/0032-oms-price-trigger-replace-gtt-oco-and-partial-bracket-fills.md) | Full price/trigger/order-type replace in `OrderStateMachine`, `PendingTrigger`/`Triggered` GTT & OCO lifecycle, `AmoScheduled`, and partial-entry-fill `BracketOrder` wired into `OrderStateMachine` snapshots |
| [`0033`](../gaps/0033-margin-collateral-settlement-dedup-and-shared-repositories.md) | SPAN/Exposure/haircutted-collateral/MTF accounting, trade-time Demat sell blocking + deletion of broken `settle_trades`, signed short liability in `evaluate_risk_budget`, lot-realization method parity (`FIFO`/`Specific`), and `&self` `AccountId`-scoped repository traits |

---

## 2. Component Specifications & Phases

### Phase 1 — Complete OMS, GTT/OCO & Partial-Fill Bracket Lifecycle (`0032`)
1. **Rich `OrderEntry` & Full Replace**:
   - Store full canonical order fields (`instrument`, `side`, `product`, `variety`, `order_type`, `price`, `trigger_price`, `disclosed_qty`, `tif`, `algo_id`, `account_id`) on `OrderEntry` and `repository::OrderRecord`.
   - Upgrade `request_replace` / `OrderEvent::ReplaceRequested` (`src/oms/mod.rs:403,1244`) to accept `ModifyRequest` deltas (price, trigger, qty, disclosed_qty, order_type, TIF) with atomic rollback on `replace_rejected`.
2. **GTT/Forever, OCO, Cover & AMO States**:
   - Add `AmoScheduled`, `PendingTrigger`, and `Triggered { child_order_id }` transitions plus two-leg OCO sibling cancellation coupling in `OrderStateMachine`.
3. **Partial-Fill `BracketOrder` Integration**:
   - Allow `BracketOrder::on_entry_fill` (`src/oms/bracket.rs:235-241`) to accumulate incremental partial entry fills, resizing protective stop and target legs proportionally, and store active brackets inside `OrderStateMachine` so `snapshot()` / `restore()` round-trip `open_brackets`.

### Phase 2 — Margin/Collateral Ledger, Settlement Unification & `&self` Repositories (`0033`)
1. **Margin, Collateral & MTF Sub-Ledger**:
   - Model `MarginBlock` (`span`, `exposure`, `option_premium`), pledged Demat collateral with per-scrip haircut & SEBI 50:50 cash ratio, and MTF funded principal + daily interest postings in `DoubleEntryLedger`.
2. **Single Settlement & Signed Valuation Engine**:
   - Block sold Demat shares into `DematHoldings::unsettled_payables` at trade execution in `SettlementEngine` (`src/portfolio.rs:169,373`), delete legacy `u64`/`i64` `Trade` + `settle_trades` (`src/portfolio.rs:1933-2065`) and duplicate `portfolio::Fill`, unify lot matching onto `capital_gains::realize_fifo` (+ `SpecificLot` selection), and fix `sizing::evaluate_risk_budget` (`src/sizing.rs:94-101`) to value at mark prices and subtract short liabilities.
3. **Object-Safe `&self` Multi-Tenant Repositories**:
   - Change `OrderRepository`, `AccountRepository`, `PositionRepository`, and `LedgerRepository` (`src/repository.rs:133-209`) from `&mut self` to `&self` (`Send + Sync` for `Arc<dyn *Repository>`) and scope `LedgerRepository::get_balance(&self, &AccountId, &AccountCode)` by `AccountId`.

### Verification
- Accounting-identity property tests, partial-fill bracket & GTT/OCO state-machine tests in `tests/` (zero inline `#[cfg(test)]`), `cargo fmt --check`, `cargo clippy --workspace --all-targets --profile prod -- -D warnings`, `make prod`.
