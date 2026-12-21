# Gap Index — `tantra-ledger`

Per workspace rule `.agents/rules/gap-tracking.md`:
- **Gaps** (`docs/gaps/XXXX-*.md`): individual missing features, stubs, or rule violations.
- **Plans** (`docs/plans/XXXX-*.md`): collections of gaps.
- Numbering is per-repo, sequential, never reused.

Dismantled from the former `docs/roadmap/` directory: every completed milestone
now lives in [`docs/design/`](../design/architecture.md) +
[`docs/design/implementation-record.md`](../design/implementation-record.md);
the remaining future work is enumerated below.

## Open Gaps

| # | Title | Severity | Status | Plan |
|---|---|---|---|---|
| [0016](0016-oms-typestate-transitions.md) | OMS lifecycle runtime-checked only; mutators bypass `transition()` | high | open (provider side done; awaits runtime consumers) | [0006](../plans/0006-design-review-2026-11.md) |
| [0018](0018-journal-invariants-and-chart-of-accounts.md) | Journal: public mutable state, no tx-id idempotency, no account kinds | high | open (provider side done; awaits runtime consumers) | [0006](../plans/0006-design-review-2026-11.md) |
| [0019](0019-event-log-and-snapshots.md) | No event log / snapshots; aggregates not serializable | high | open | [0006](../plans/0006-design-review-2026-11.md) |
| [0020](0020-tax-lot-classification-and-dates.md) | Lot book lacks product classification; UTC dates, hard-coded holding period | medium | open | [0006](../plans/0006-design-review-2026-11.md) |
| [0021](0021-corporate-action-rounding.md) | Fractional-share handling in split/bonus/demerger unspecified | medium | open (ledger rounding done; awaits core total-basis `Money` + runtime) | [0006](../plans/0006-design-review-2026-11.md) |
| [0022](0022-bounded-state-and-snapshots.md) | Unbounded per-process maps; no eviction or rollover | medium | open (ledger side done; awaits runtime rollover/adoption) | [0006](../plans/0006-design-review-2026-11.md) |
| [0025](0025-concentration-signed-books.md) | `concentration` rejects short positions / negative cash (no signed, gross-exposure books) | medium | open | consumer: `tantra-runtime` plan 0014 A3b |
| [0026](0026-cashflow-mpo-serde-contract.md) | Cash-flow MPO inputs/plan (`HeldBook`, `CashFlowMpoStep`, `CashFlowMpoConfig`, `CashFlowMpoPlan`) have no serde/`JsonSchema` contract; blocks the Python binding | medium | open | consumer: `tantra-ffi` plan 0006 / gap 0012 |
| [0027](0027-full-pool-rebalance-and-unaffordable-pruning.md) | Discrete full-pool sells-before-buys equal-weight rebalancer, `--ignore-unaffordable` first-SIP pruning, partial-listing tolerance, and greedy residual sweep missing alongside buy-only `cashflow_mpo` | medium | open | consumers: `tantra-runtime` 0056, `tantra-ui` 0015, `tantra-ui-web` 0093 |
| [0028](0028-non-india-statutory-fee-schedules.md) | Non-India statutory fee schedules (US, UK, JP) not implemented | medium | open | consumer: `tantra-runtime-backtest` (closed gap 0037) |

## Closed Gaps

| # | Title | Closed In |
|---|---|---|
| 0015 | `apply_fill` ignored the fill side (same-direction fill booked as close) | Closed 2026-12-07 (`6083a3b`): legacy side-blind `apply_fill`/`apply_fill_to_account` deleted; `AccountState::apply_position_fill(instrument, OrderSide, ..)` is the single aggregate-owned rule and `apply_bracket_exits` is built on it. Tests `portfolio_apply_fill_tests` (7 + proptest), `portfolio_bracket_fifo_tests`. |
| 0017 | No exec-id dedupe: replayed fills double-counted | Closed 2026-12-02 (`8e7c7c9`, plan [0006](../plans/0006-design-review-2026-11.md)): `OrderStateMachine::process_fill(&FillReport)` is idempotent by `(client_order_id, fill_id)` (`FillOutcome::Duplicate`, also after `Filled`), all-or-nothing Decimal VWAP `avg_fill_price`, per-order fees/brokerage, bounded `exec_ids` (`MAX_FILLS_PER_ORDER`); `OmsSnapshot` sums real fees/commission and drops the always-zero `today_pnl`. `OrderEntry`/`OrderRecord` unification stays with plan 0006 R1. Tests `oms_fill_dedup_tests` (7 incl. proptest). |
| 0024 | Closed-book MPO lacks periodic cash-flow (`SIP`) discrete allocation, duplicates `ordered_bounds`, and lacks `XIRR` | Closed 2026-11-28 (plan 0007): shared `constraints::prepare_constraints` replaces `prepare_input`/`mpo.rs::ordered_bounds` (`ebe0c4f`); `multi_period_cashflow_optimize` — `CashFlowSchedule` expansion, buy-only deficit split (anti-accumulation), fee-aware `allocate_discrete` via `FeeSchedulePort`, carry-forward cash (`95e7f15`); exact-`Decimal` `xnpv`/`xirr`/`twrr_series` + `XirrError` in `tantra-ledger-performance` (`fe0d650`). Tests `cashflow_mpo_tests` (8), `xirr_tests` (10), `xirr_proptest`. |
| 0023 | Missing `Constraint::GroupBounds` (sector/asset caps) and incremental concentration/Euler-risk delta | Closed 2026-11-28 (plan 0007, `ebe0c4f`): `Constraint::GroupBounds` + `project_group_box_simplex` (exact nested water-fill for disjoint groups, Dykstra for overlapping; jointly infeasible sets fail closed); `concentration::{compute_concentration_snapshot, compute_impact_delta, euler_risk_shares, apply_trades}` producing L0 `PortfolioImpactDelta` + accumulation flags. Tests `group_bounds_tests` (9), `group_bounds_proptest`, `concentration_delta_tests` (9). |
| 0014 | Corporate actions not scoped to an instrument; non-idempotent | Closed 2026-11-25 (plan [0006](../plans/0006-design-review-2026-11.md)): added required `instrument: InstrumentId` to all `CorporateAction` variants (`CORPORATE_ACTION_WIRE_VERSION = 2`, no serde defaults), filtered lots/positions by `instrument` and `entry_date < ex_date`, added deterministic SHA-256 `ActionId` + `AccountState::applied_corporate_actions: BTreeSet<ActionId>` for strict idempotency, switched `Dividend.amount_per_share` & `record_dividend` to `Money` (major units, currency-checked), and used collision-free `{lot_id}:DM:{action_id}` demerger lot IDs; `corporate_action_scoping_tests` (7 incl. proptest), `per_lot_corporate_action_tests` (10), `unit_tests` (23), `apply_fill_tests` (7), `bracket_fifo_tests` (5), `clearing_calendar_injection_tests` (7). |
| 0012 | No bracket-order (SL/TSL) OMS lifecycle — entry + SL/target child orders, TSL modify events, stop-trigger close (Elephant Edge EE+) | Closed 2026-11-17 (T12.7, `1e296d7`): `BracketOrder` aggregate + `BracketId` + `BracketEvent` (EntryFilled/StopMoved/PartialExit/StopTriggered/Closed) — `new` (stop-side validation), `on_entry_fill`, `apply_stop_update` (never-widen + qty ≤ open → `StopWidening`/`StopQtyExceedsOpen`), `on_partial_exit` (short-flip guard + FIFO target removal), `on_stop_trigger` (exact-Decimal realized PnL), `apply_fill_to_bracket` routing; `OmsSnapshot.open_brackets: Vec<BracketView>` (serde-defaulted); new `OrderError` variants. Tests `bracket_tests` (12) + `bracket_snapshot_tests` (4) + `bracket_proptest`; 55 passed. Follow-on: FIFO P&L realization via `portfolio.apply_fill` (oms crate has no portfolio dep yet). |
| 0001 | Allocation `Hrp` objective declared but not implemented | plan 0003 — HRP solver (correlation-distance single linkage, quasi-diagonalization, recursive bisection), `2026-11-13` |
| 0002 | Allocation `BlackLitterman` objective declared but not implemented | plan 0003 — `BlackLittermanViews`/`View` inputs + posterior blend, `2026-11-13` |
| 0003 | Allocation bound handling is clip-and-renormalize, not exact bound-constrained QP | plan 0003 — `project_box_simplex` + projected Sharpe / projected fixed point / HRP projection, `2026-11-13` |
| 0004 | Discrete / whole-share allocation not implemented | plan 0003 — `allocate_discrete` (iterative largest-remainder), `2026-11-13` |
| 0005 | Performance `MetricsInput::new()` mints `as_of` via `Utc::now()` | plan 0004 — `as_of` required constructor arg; runtime call sites updated, `2026-11-13` |
| 0006 | Performance edge score is a v1 placeholder formula | plan 0004 — v2 weighted spec (`EDGE_SCORE_VERSION = 2`), `2026-11-13` |
| 0007 | Portfolio `ClearingCalendar::new()` hardcodes NSE holidays 2024–2026 | plan 0005 — `new()` is an empty weekend-only calendar; real holidays injected via `with_holidays` (provider `tantra-data` gap 0015, consumer `tantra-runtime-backtest::NseTradingCalendar`), `2026-11-13` |
| 0008 | Corporate-action adjustments are aggregate-level, not per-lot | plan 0005 — per-lot `adjust_lot_for_*` + `AccountState::apply_corporate_actions_to_lots` (positions rebuilt as projections over the lot book), `2026-11-13` |
| 0009 | Journal exchange turnover fee tables fall back to NSE cash-segment rate for NFO/MCX/CDS | plan 0005 — per-segment Decimal tables in `tantra-market-finance::india::costs::segments`; `compute_charges` looks the segment rate up, `2026-11-13` |
| 0010 | Golden contract-note framework runs on the legacy floor-rounded fee track | plan 0005 — `GoldenTestRunner` switched onto `compute_charges`; fixtures re-based onto the canonical track (full pass at 1 paise), `2026-11-13` |
| 0011 | OMS context types (`OmsConfig`, `MarketData`, `PortfolioRiskState`) defined but not wired into validation | plan 0005 — `validate_order_against_context` + `submit_order_with_context` + maintained `OmsSnapshot`, `2026-11-13` |
| 0013 | Multi-Period Optimizer (MPO) not implemented | plan `tantra-agent` 0007 Track 4 Ph 11 2026-11-14 — `mpo::{multi_period_optimize, MpoConfig, MpoStep, MpoResult}` (per-period box-constrained solve + turnover cap + `tc·turnover² + penalty·turnover` friction; 6 tests), commit `126087f` |
